//! The job, request-log and audit reads of the console (ingestion contract, "Jobs",
//! "Requests" and "Automation, rulesets, audit"): `GET /jobs`, `/jobs/{id}`,
//! `/jobs/{id}/attempts`, `/requests/{id}/log` and `/audit`. Reads only.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::query::{cursor, known, limit, pairs, text, uuid};
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, operator};

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
/// The most log lines and audit rows one detail answer carries.
const BOUND: i64 = 200;
const STATES: [&str; 5] = ["queued", "running", "succeeded", "failed", "cancelled"];

/// A timestamp column as RFC 3339 UTC text with microseconds.
macro_rules! iso {
    ($column:literal) => {
        concat!(
            "to_char(",
            $column,
            " at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
        )
    };
}

/// One job as the console shows it. The cursor is internal and not shown.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct JobView {
    id: Uuid,
    kind: String,
    request_id: Option<Uuid>,
    state: String,
    priority: i16,
    run_after: String,
    attempt: i32,
    max_attempts: i32,
    lease_owner: Option<String>,
    lease_expires_at: Option<String>,
    heartbeat_at: Option<String>,
    cancel_requested: bool,
    error_class: Option<String>,
    error_code: Option<String>,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    #[serde(skip)]
    created_micros: i64,
}

macro_rules! job_columns {
    () => {
        concat!(
            "id, kind, request_id, state, priority, ",
            iso!("run_after"),
            " as run_after, attempt, max_attempts, lease_owner, ",
            iso!("lease_expires_at"),
            " as lease_expires_at, ",
            iso!("heartbeat_at"),
            " as heartbeat_at, cancel_requested, error_class, error_code, ",
            iso!("created_at"),
            " as created_at, ",
            iso!("started_at"),
            " as started_at, ",
            iso!("finished_at"),
            " as finished_at, (extract(epoch from created_at) * 1000000)::bigint as created_micros"
        )
    };
}

const JOBS: &str = concat!(
    "select ",
    job_columns!(),
    " from jobs
     where ($1::text is null or state = $1)
       and ($2::uuid is null or request_id = $2)
       and ($3::bigint is null
            or ((extract(epoch from created_at) * 1000000)::bigint, id) < ($3, $4))
     order by created_at desc, id desc
     limit $5"
);

const JOB: &str = concat!("select ", job_columns!(), " from jobs where id = $1");

#[derive(Default)]
struct JobFilter {
    state: Option<String>,
    request: Option<Uuid>,
    after: Option<(i64, Uuid)>,
    limit: i64,
}

fn parse_jobs(raw: Option<&str>) -> Result<JobFilter, Failure> {
    let mut filter = JobFilter {
        limit: DEFAULT_LIMIT,
        ..JobFilter::default()
    };
    for (name, value) in pairs(raw) {
        match name {
            "state" => filter.state = Some(known(value, &STATES, "state")?),
            "request_id" => filter.request = Some(uuid(value, "request_id")?),
            "after" => filter.after = Some(cursor(value).ok_or(Failure::Invalid("after"))?),
            "limit" => filter.limit = limit(value, MAX_LIMIT)?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    Ok(filter)
}

#[derive(Serialize)]
struct JobPage {
    items: Vec<JobView>,
    next: Option<String>,
}

/// `GET /api/ingestion/jobs`: newest first, filters `state` and `request_id`, keyset `after`.
pub(crate) async fn jobs_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let filter = parse_jobs(raw.as_deref())?;
    let (micros, id) = filter.after.unzip();
    let mut items: Vec<JobView> = sqlx::query_as(JOBS)
        .bind(&filter.state)
        .bind(filter.request)
        .bind(micros)
        .bind(id.unwrap_or_else(Uuid::nil))
        .bind(filter.limit + 1)
        .fetch_all(&signed.pool)
        .await?;
    let keep = usize::try_from(filter.limit).unwrap_or(0);
    let more = items.len() > keep;
    items.truncate(keep);
    let next = more
        .then(|| {
            items
                .last()
                .map(|j| format!("{}_{}", j.created_micros, j.id))
        })
        .flatten();
    Ok(private_json(StatusCode::OK, &JobPage { items, next }))
}

/// One job by id.
pub(crate) async fn load_job(pool: &PgPool, id: Uuid) -> Result<Option<JobView>, sqlx::Error> {
    sqlx::query_as(JOB).bind(id).fetch_optional(pool).await
}

/// `GET /api/ingestion/jobs/{id}`.
pub(crate) async fn job_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    load_job(&signed.pool, id)
        .await?
        .map(|job| private_json(StatusCode::OK, &job))
        .ok_or(Failure::NotFound)
}

#[derive(Serialize, sqlx::FromRow)]
struct AttemptView {
    attempt_no: i32,
    status: String,
    started_at: String,
    finished_at: Option<String>,
    error_class: Option<String>,
    error_code: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct LogLine {
    at: String,
    level: String,
    message: String,
    fields: serde_json::Value,
}

#[derive(Serialize)]
struct Attempts {
    attempts: Vec<AttemptView>,
    log: Vec<LogLine>,
}

const ATTEMPTS: &str = concat!(
    "select attempt_no, status, ",
    iso!("started_at"),
    " as started_at, ",
    iso!("finished_at"),
    " as finished_at, error_class, error_code
     from request_attempts where job_id = $1 order by attempt_no limit $2"
);

/// The newest lines, oldest first.
const LOG: &str = concat!(
    "select * from (select ",
    iso!("at"),
    " as at, level, message, fields, at as raw from job_log
     where job_id = $1 order by raw desc limit $2) newest order by raw"
);

async fn exists(pool: &PgPool, sql: &'static str, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(sql).bind(id).fetch_one(pool).await
}

/// `GET /api/ingestion/jobs/{id}/attempts`: the runs of the job and the newest 200 log lines.
pub(crate) async fn attempts_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    if !exists(
        &signed.pool,
        "select exists (select 1 from jobs where id = $1)",
        id,
    )
    .await?
    {
        return Err(Failure::NotFound);
    }
    let attempts = sqlx::query_as(ATTEMPTS)
        .bind(id)
        .bind(BOUND)
        .fetch_all(&signed.pool)
        .await?;
    let log = sqlx::query_as(LOG)
        .bind(id)
        .bind(BOUND)
        .fetch_all(&signed.pool)
        .await?;
    Ok(private_json(StatusCode::OK, &Attempts { attempts, log }))
}

#[derive(Serialize, sqlx::FromRow)]
struct AuditView {
    id: i64,
    actor: String,
    action: String,
    target_type: String,
    target_id: Uuid,
    details: serde_json::Value,
    job_id: Option<Uuid>,
    at: String,
}

macro_rules! audit_columns {
    () => {
        concat!(
            "id, actor, action, target_type, target_id, details, job_id, ",
            iso!("at"),
            " as at"
        )
    };
}

const REQUEST_LOG: &str = concat!(
    "select * from (select ",
    audit_columns!(),
    " from audit_log where target_type = 'request' and target_id = $1
     order by id desc limit $2) newest order by id"
);

#[derive(Serialize)]
struct Items<T> {
    items: Vec<T>,
}

/// `GET /api/ingestion/requests/{id}/log`: the request's audit rows with the job that caused
/// each, newest 200, oldest first.
pub(crate) async fn request_log_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    if !exists(
        &signed.pool,
        "select exists (select 1 from requests where id = $1)",
        id,
    )
    .await?
    {
        return Err(Failure::NotFound);
    }
    let items: Vec<AuditView> = sqlx::query_as(REQUEST_LOG)
        .bind(id)
        .bind(BOUND)
        .fetch_all(&signed.pool)
        .await?;
    Ok(private_json(StatusCode::OK, &Items { items }))
}

const AUDIT: &str = concat!(
    "select ",
    audit_columns!(),
    " from audit_log
     where ($1::text is null or actor = $1)
       and ($2::text is null or action = $2)
       and ($3::uuid is null or target_id = $3)
       and ($4::bigint is null or id < $4)
     order by id desc limit $5"
);

#[derive(Default)]
struct AuditFilter {
    actor: Option<String>,
    action: Option<String>,
    target: Option<Uuid>,
    after: Option<i64>,
    limit: i64,
}

fn parse_audit(raw: Option<&str>) -> Result<AuditFilter, Failure> {
    let mut filter = AuditFilter {
        limit: DEFAULT_LIMIT,
        ..AuditFilter::default()
    };
    for (name, value) in pairs(raw) {
        match name {
            "actor" => filter.actor = Some(text(value, ("actor", 100))?),
            "action" => filter.action = Some(text(value, ("action", 100))?),
            "target_id" => filter.target = Some(uuid(value, "target_id")?),
            "after" => filter.after = Some(value.parse().map_err(|_| Failure::Invalid("after"))?),
            "limit" => filter.limit = limit(value, MAX_LIMIT)?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    Ok(filter)
}

#[derive(Serialize)]
struct AuditPage {
    items: Vec<AuditView>,
    next: Option<String>,
}

/// `GET /api/ingestion/audit`: newest first, filters `actor`, `action`, `target_id`, keyset
/// `after` (the last id of the previous page).
pub(crate) async fn audit_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let filter = parse_audit(raw.as_deref())?;
    let mut items: Vec<AuditView> = sqlx::query_as(AUDIT)
        .bind(&filter.actor)
        .bind(&filter.action)
        .bind(filter.target)
        .bind(filter.after)
        .bind(filter.limit + 1)
        .fetch_all(&signed.pool)
        .await?;
    let keep = usize::try_from(filter.limit).unwrap_or(0);
    let more = items.len() > keep;
    items.truncate(keep);
    let next = more
        .then(|| items.last().map(|a| a.id.to_string()))
        .flatten();
    Ok(private_json(StatusCode::OK, &AuditPage { items, next }))
}
