//! `GET /api/ingestion/requests/{id}/document` and `/review` (ingestion contract, "Requests"):
//! what curation decided and what a person must look at. Database rows only: the document file
//! (sections, entities with evidence) is read by a later step, and the full scraped text never
//! leaves the service.

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::query::{known, pairs};
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, operator};

const STATES: [&str; 3] = ["open", "resolved", "dismissed"];
/// The most review items one answer carries.
const BOUND: i64 = 200;

macro_rules! iso {
    ($column:literal) => {
        concat!(
            "to_char(",
            $column,
            " at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
        )
    };
}

/// The latest curated document of a request, without its file.
#[derive(Serialize, sqlx::FromRow)]
struct DocumentView {
    id: Uuid,
    version_no: i32,
    doc_hash: String,
    ruleset_hash: String,
    validation_status: String,
    issues: serde_json::Value,
    forced: bool,
    created_at: String,
}

const DOCUMENT: &str = concat!(
    "select id, version_no, doc_hash, ruleset_hash, validation_status, issues, forced, ",
    iso!("created_at"),
    " as created_at from curated_documents where request_id = $1
     order by version_no desc limit 1"
);

async fn request_exists(pool: &PgPool, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select exists (select 1 from requests where id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await
}

/// `GET /api/ingestion/requests/{id}/document`: the latest curated document's row; `not_found`
/// for an unknown request or one with no document yet.
pub(crate) async fn document_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let found: Option<DocumentView> = sqlx::query_as(DOCUMENT)
        .bind(id)
        .fetch_optional(&signed.pool)
        .await?;
    found
        .map(|document| private_json(StatusCode::OK, &document))
        .ok_or(Failure::NotFound)
}

#[derive(Serialize, sqlx::FromRow)]
struct ReviewItem {
    id: Uuid,
    curated_document_id: Option<Uuid>,
    kind: String,
    state: String,
    payload: serde_json::Value,
    resolution: Option<serde_json::Value>,
    resolved_by: Option<String>,
    resolved_at: Option<String>,
    created_at: String,
}

const ITEMS: &str = concat!(
    "select id, curated_document_id, kind, state, payload, resolution, resolved_by, ",
    iso!("resolved_at"),
    " as resolved_at, ",
    iso!("created_at"),
    " as created_at from review_items
     where request_id = $1 and state = $2 order by created_at, id limit $3"
);

#[derive(Serialize)]
struct Items {
    items: Vec<ReviewItem>,
}

fn wanted_state(raw: Option<&str>) -> Result<String, Failure> {
    let mut state = "open".to_owned();
    for (name, value) in pairs(raw) {
        match name {
            "state" => state = known(value, &STATES, "state")?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    Ok(state)
}

/// `GET /api/ingestion/requests/{id}/review`: the request's review items in one `state`
/// (default `open`), oldest first, at most 200.
pub(crate) async fn review_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    operator(request.headers(), &signed).await?;
    let state = wanted_state(request.uri().query())?;
    if !request_exists(&signed.pool, id).await? {
        return Err(Failure::NotFound);
    }
    let items = sqlx::query_as(ITEMS)
        .bind(id)
        .bind(state)
        .bind(BOUND)
        .fetch_all(&signed.pool)
        .await?;
    Ok(private_json(StatusCode::OK, &Items { items }))
}
