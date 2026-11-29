//! `POST /api/ingestion/jobs/{id}/cancel` and `/retry` (ingestion contract, "Jobs"). A job of a
//! request is acted on through its request, so the request and its jobs never disagree: cancel
//! is the request's `cancel`, retry the request's `retry` of its newest job. A job that is not
//! in a state the action fits is `409 invalid_transition`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use uuid::Uuid;

use crate::job_reads::load_job;
use crate::reply::{Failure, private_json};
use crate::request_action_route::failure;
use crate::request_actions::{Action, act};
use crate::signed_in::{SignedIn, operator};

/// A job's request, its state and whether it is the request's newest job.
struct Facts {
    request: Option<Uuid>,
    state: String,
    newest: bool,
}

async fn facts(pool: &sqlx::PgPool, id: Uuid) -> Result<Option<Facts>, sqlx::Error> {
    let row: Option<(Option<Uuid>, String, bool)> = sqlx::query_as(
        "select j.request_id, j.state,
                j.id = (select id from jobs where request_id = j.request_id
                         order by created_at desc, id desc limit 1)
           from jobs j where j.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(request, state, newest)| Facts {
        request,
        state,
        newest,
    }))
}

/// The events a job's state accepts, for `details.allowed`.
fn allowed(action: Action, state: &str) -> Vec<&'static str> {
    match (action, state) {
        (Action::Cancel, "queued" | "running") => vec!["cancel"],
        (Action::Retry, "failed") => vec!["retry"],
        _ => Vec::new(),
    }
}

async fn run(
    signed: &SignedIn,
    (id, action): (Uuid, Action),
    headers: &HeaderMap,
) -> Result<Response, Failure> {
    let user = operator(headers, signed).await?;
    let found = facts(&signed.pool, id).await?.ok_or(Failure::NotFound)?;
    // why: only the newest job of a request can be acted on; an older one is history.
    let list = if found.newest {
        allowed(action, &found.state)
    } else {
        Vec::new()
    };
    let request = found.request.filter(|_| !list.is_empty());
    let Some(request) = request else {
        return Err(Failure::InvalidTransition(list));
    };
    let actor = format!("user:{user}");
    act(
        &signed.pool,
        (request, action),
        (&actor, signed.clock.now()),
    )
    .await
    .map_err(failure)?;
    let shown = shown_job(&signed.pool, (id, request, action)).await?;
    Ok(private_json(StatusCode::OK, &shown))
}

/// The job the answer shows: the same job after a cancel, the newest one after a retry.
async fn shown_job(
    pool: &sqlx::PgPool,
    (id, request, action): (Uuid, Uuid, Action),
) -> Result<crate::job_reads::JobView, Failure> {
    let target = match action {
        Action::Retry => sqlx::query_scalar(
            "select id from jobs where request_id = $1 order by created_at desc, id desc limit 1",
        )
        .bind(request)
        .fetch_one(pool)
        .await?,
        Action::Cancel | Action::Discard | Action::Reprocess => id,
    };
    load_job(pool, target).await?.ok_or(Failure::Internal)
}

/// `POST /api/ingestion/jobs/{id}/cancel`.
pub(crate) async fn cancel_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    run(&signed, (id, Action::Cancel), &headers).await
}

/// `POST /api/ingestion/jobs/{id}/retry`.
pub(crate) async fn retry_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    run(&signed, (id, Action::Retry), &headers).await
}
