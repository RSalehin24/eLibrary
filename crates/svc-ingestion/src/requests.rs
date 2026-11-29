//! Requests in the database (domain model section 2, state machines section 1): creating one
//! with its first job, and the one function that changes its status. A change compares
//! `state_version`, checks the transition table (`transition.rs`) and writes the `audit_log`
//! row and the console `events` row in the caller's transaction.

use platform_time::Instant;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::queue::{Kind, NewJob, QueueError, enqueue};
use crate::retry::ErrorClass;
use crate::transition::{Event, Next, Outcome, Snapshot, Status, allowed, next};

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error("request database error: {0}")]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Queue(#[from] QueueError),
    /// Another active request has this source URL.
    #[error("an active request exists for this source URL")]
    ActiveRequestExists,
    #[error("no such request")]
    NotFound,
    /// The request changed since the caller read it.
    #[error("the request is at version {current}, not {expected}")]
    Stale { expected: i64, current: i64 },
    /// The event is not allowed from the current state (409 `invalid_transition`).
    #[error("`{event}` is not allowed from `{status}`")]
    NotAllowed {
        event: &'static str,
        status: &'static str,
        allowed: Vec<&'static str>,
    },
    #[error("a request row holds an unknown status or outcome")]
    UnknownState,
}

fn url_taken(error: sqlx::Error) -> RequestError {
    let name = error
        .as_database_error()
        .and_then(|database| database.constraint());
    if name == Some("requests_one_active_per_url") {
        RequestError::ActiveRequestExists
    } else {
        RequestError::Sql(error)
    }
}

/// How the request got its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Mirror(Uuid),
    Url,
}

/// A request to insert, `queued`, with its `scrape` job.
#[derive(Debug, Clone)]
pub struct NewRequest {
    pub id: Uuid,
    pub source: Source,
    pub url_key: String,
    /// `operator` or `automation`.
    pub origin: &'static str,
    pub requested_by: String,
    /// `create`, `refresh_existing` or `new_edition`.
    pub intent: &'static str,
    pub book_id: Uuid,
    pub parent_request_id: Option<Uuid>,
    pub edition_label: Option<String>,
    pub target_book_id: Option<Uuid>,
    /// The `scrape` job: its id and its attempt limit.
    pub scrape_job: (Uuid, i32),
}

const INSERT: &str = "insert into requests (id, source_kind, mirror_entry_id, url_key, origin,
        requested_by, status, step, intent, parent_request_id, edition_label, target_book_id,
        book_id, created_at, updated_at)
     values ($1, $2, $3, $4, $5, $6, 'queued', 'scrape', $7, $8, $9, $10, $11, $12, $12)";

async fn insert(
    conn: &mut PgConnection,
    now: Instant,
    new: &NewRequest,
) -> Result<(), RequestError> {
    let (kind, entry) = match new.source {
        Source::Mirror(entry) => ("mirror", Some(entry)),
        Source::Url => ("url", None),
    };
    sqlx::query(INSERT)
        .bind(new.id)
        .bind(kind)
        .bind(entry)
        .bind(&new.url_key)
        .bind(new.origin)
        .bind(&new.requested_by)
        .bind(new.intent)
        .bind(new.parent_request_id)
        .bind(&new.edition_label)
        .bind(new.target_book_id)
        .bind(new.book_id)
        .bind(now.to_offset_date_time())
        .execute(conn)
        .await
        .map_err(url_taken)?;
    Ok(())
}

fn scrape_job(new: &NewRequest, now: Instant) -> NewJob {
    NewJob {
        id: new.scrape_job.0,
        kind: Kind::Scrape,
        request_id: Some(new.id),
        priority: 0,
        run_after: now,
        max_attempts: new.scrape_job.1,
        idempotency_key: format!("scrape:{}:1", new.id),
        cursor: serde_json::json!({}),
    }
}

/// Creates a request and its first job, and writes the audit and event rows. A second active
/// request for the same URL gives `ActiveRequestExists` and writes nothing.
///
/// # Errors
/// On a database error or a busy URL.
pub async fn create(
    conn: &mut PgConnection,
    now: Instant,
    new: &NewRequest,
) -> Result<(), RequestError> {
    insert(conn, now, new).await?;
    enqueue(&mut *conn, now, scrape_job(new, now)).await?;
    let entry = Audit {
        actor: &new.requested_by,
        action: "request.create",
        target: new.id,
        job_id: None,
        details: serde_json::json!({
            "url_key": new.url_key, "origin": new.origin, "intent": new.intent,
        }),
        now,
    };
    audit(conn, &entry).await?;
    let payload = serde_json::json!({"status": "queued", "step": "scrape", "state_version": 0});
    emit(
        conn,
        &Outbox {
            request: new.id,
            payload,
            now,
        },
    )
    .await
}

/// The request a change is for, as the caller last read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub id: Uuid,
    pub state_version: i64,
}

/// Locks a request and reads its current revision, for a caller that holds the right to change
/// it (a worker with a lease) and has no earlier read to compare with.
///
/// # Errors
/// `NotFound` or a database error.
pub async fn revision_of(conn: &mut PgConnection, id: Uuid) -> Result<Revision, RequestError> {
    let (_, state_version) = current(conn, id).await?;
    Ok(Revision { id, state_version })
}

/// The status and outcome of a request, locking its row.
///
/// # Errors
/// `NotFound` or a database error.
pub async fn state_of(conn: &mut PgConnection, id: Uuid) -> Result<Snapshot, RequestError> {
    Ok(current(conn, id).await?.0)
}

/// Who changes it, and when.
#[derive(Debug, Clone, Copy)]
pub struct Stamp<'a> {
    /// `user:<id>`, `automation` or `worker`.
    pub actor: &'a str,
    pub now: Instant,
}

/// One status change.
#[derive(Debug, Clone)]
pub struct Change<'a> {
    pub revision: Revision,
    pub event: Event,
    pub stamp: Stamp<'a>,
    pub job_id: Option<Uuid>,
    /// The step shown next (display only).
    pub step: Option<&'static str>,
    pub error: Option<(ErrorClass, &'a str)>,
    /// Required with `Published` (the table's check refuses a published request without one).
    pub version_id: Option<Uuid>,
}

impl<'a> Change<'a> {
    #[must_use]
    pub fn new(revision: Revision, event: Event, stamp: Stamp<'a>) -> Self {
        Self {
            revision,
            event,
            stamp,
            job_id: None,
            step: None,
            error: None,
            version_id: None,
        }
    }
}

/// The request after a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub status: Status,
    pub outcome: Option<Outcome>,
    pub state_version: i64,
}

async fn current(conn: &mut PgConnection, id: Uuid) -> Result<(Snapshot, i64), RequestError> {
    let row = sqlx::query(
        "select status, outcome, discarded, state_version from requests where id = $1 for update",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or(RequestError::NotFound)?;
    let status: String = row.try_get("status")?;
    let outcome: Option<String> = row.try_get("outcome")?;
    let outcome = outcome
        .map(|text| Outcome::parse(&text).ok_or(RequestError::UnknownState))
        .transpose()?;
    let snapshot = Snapshot {
        status: Status::parse(&status).ok_or(RequestError::UnknownState)?,
        outcome,
        discarded: row.try_get("discarded")?,
    };
    Ok((snapshot, row.try_get("state_version")?))
}

const UPDATE: &str = "update requests set status = $2, outcome = $3, discarded = $4,
        cancel_requested = coalesce($5, cancel_requested), step = coalesce($6, step),
        last_error_class = case when $7 then null else coalesce($8, last_error_class) end,
        last_error_code = case when $7 then null else coalesce($9, last_error_code) end,
        version_id = coalesce($10, version_id), updated_at = $11, state_version = state_version + 1
     where id = $1
     returning state_version";

async fn write(
    conn: &mut PgConnection,
    change: &Change<'_>,
    to: &Next,
) -> Result<i64, RequestError> {
    let state = to.snapshot;
    sqlx::query_scalar(UPDATE)
        .bind(change.revision.id)
        .bind(state.status.as_str())
        .bind(state.outcome.map(Outcome::as_str))
        .bind(state.discarded)
        .bind(to.cancel_flag)
        .bind(change.step)
        .bind(change.event.clears_error())
        .bind(change.error.map(|(class, _)| class.as_str()))
        .bind(change.error.map(|(_, code)| code))
        .bind(change.version_id)
        .bind(change.stamp.now.to_offset_date_time())
        .fetch_one(conn)
        .await
        .map_err(url_taken)
}

/// Applies one event: locks the request row, compares the version, checks the table, updates,
/// and appends the audit and event rows. Nothing is written when it fails.
///
/// # Errors
/// `NotFound`, `Stale`, `NotAllowed`, `ActiveRequestExists` (a retry whose URL is taken again),
/// or a database error.
pub async fn apply(conn: &mut PgConnection, change: &Change<'_>) -> Result<Moved, RequestError> {
    let (from, version) = current(conn, change.revision.id).await?;
    if version != change.revision.state_version {
        return Err(RequestError::Stale {
            expected: change.revision.state_version,
            current: version,
        });
    }
    let to = next(from, change.event).ok_or_else(|| RequestError::NotAllowed {
        event: change.event.as_str(),
        status: from.status.as_str(),
        allowed: allowed(from),
    })?;
    let state_version = write(conn, change, &to).await?;
    let done = Applied {
        from,
        to: to.snapshot,
        state_version,
    };
    record(conn, change, &done).await?;
    Ok(Moved {
        status: to.snapshot.status,
        outcome: to.snapshot.outcome,
        state_version,
    })
}

#[derive(Clone, Copy)]
struct Applied {
    from: Snapshot,
    to: Snapshot,
    state_version: i64,
}

impl Applied {
    fn details(&self) -> serde_json::Value {
        serde_json::json!({
            "from": self.from.status.as_str(), "to": self.to.status.as_str(),
            "outcome": self.to.outcome.map(Outcome::as_str), "state_version": self.state_version,
        })
    }

    fn payload(&self, step: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "status": self.to.status.as_str(), "outcome": self.to.outcome.map(Outcome::as_str),
            "step": step, "state_version": self.state_version,
        })
    }
}

async fn record(
    conn: &mut PgConnection,
    change: &Change<'_>,
    done: &Applied,
) -> Result<(), RequestError> {
    let action = format!("request.{}", change.event.as_str());
    let entry = Audit {
        actor: change.stamp.actor,
        action: &action,
        target: change.revision.id,
        job_id: change.job_id,
        details: done.details(),
        now: change.stamp.now,
    };
    audit(conn, &entry).await?;
    let row = Outbox {
        request: change.revision.id,
        payload: done.payload(change.step),
        now: change.stamp.now,
    };
    emit(conn, &row).await
}

struct Audit<'a> {
    actor: &'a str,
    action: &'a str,
    target: Uuid,
    job_id: Option<Uuid>,
    details: serde_json::Value,
    now: Instant,
}

async fn audit(conn: &mut PgConnection, entry: &Audit<'_>) -> Result<(), RequestError> {
    sqlx::query(
        "insert into audit_log (actor, action, target_type, target_id, details, job_id, at)
         values ($1, $2, 'request', $3, $4, $5, $6)",
    )
    .bind(entry.actor)
    .bind(entry.action)
    .bind(entry.target)
    .bind(&entry.details)
    .bind(entry.job_id)
    .bind(entry.now.to_offset_date_time())
    .execute(conn)
    .await?;
    Ok(())
}

/// Serialises event inserts until commit, so the console stream can follow ids without gaps.
const EVENT_ORDER_LOCK: i64 = 0x0001_B6E5_7001;

struct Outbox {
    request: Uuid,
    payload: serde_json::Value,
    now: Instant,
}

async fn emit(conn: &mut PgConnection, row: &Outbox) -> Result<(), RequestError> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(EVENT_ORDER_LOCK)
        .execute(&mut *conn)
        .await?;
    let id: i64 = sqlx::query_scalar(
        "insert into events (type, request_id, payload, created_at)
         values ('request.changed', $1, $2, $3) returning id",
    )
    .bind(row.request)
    .bind(&row.payload)
    .bind(row.now.to_offset_date_time())
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("select pg_notify('ingestion_events', $1)")
        .bind(id.to_string())
        .execute(conn)
        .await?;
    Ok(())
}
