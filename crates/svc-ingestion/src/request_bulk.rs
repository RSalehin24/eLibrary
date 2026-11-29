//! `POST /api/ingestion/requests/bulk-actions` (ingestion contract, "Requests"): one action on
//! up to 100 requests. Each item runs in its own transaction (state machines section 1), so one
//! refusal never undoes another; every item gets a result, and nothing is skipped silently. A
//! repeat is harmless: an item already past the action is refused by the state table and
//! reported, and nothing is written for it.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::reply::{Failure, private_json};
use crate::request_actions::{Action, ActionError, act};
use crate::requests::RequestError;
use crate::signed_in::{SignedIn, operator};

/// The most requests one bulk action may name (my choice, not in the limits table).
pub(crate) const MAX_ITEMS: usize = 100;
/// 100 UUIDs with their quotes and commas, with room for the action name.
const MAX_BODY: usize = 8 * 1_024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    action: String,
    request_ids: Vec<Uuid>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
struct ItemResult {
    request_id: Uuid,
    ok: bool,
    /// What refused the item: `not_found`, `invalid_transition`, `conflict` or `internal_error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
}

#[derive(Serialize)]
struct Results {
    results: Vec<ItemResult>,
}

fn code_of(error: &ActionError) -> &'static str {
    match error {
        ActionError::Request(RequestError::NotFound) => "not_found",
        ActionError::Request(RequestError::NotAllowed { .. }) => "invalid_transition",
        ActionError::Request(RequestError::ActiveRequestExists) => "conflict",
        ActionError::Request(_)
        | ActionError::Queue(_)
        | ActionError::Sql(_)
        | ActionError::NoJob => "internal_error",
    }
}

/// The parsed body: the action and the distinct ids in the order given.
fn parsed(bytes: &[u8]) -> Result<(Action, Vec<Uuid>), Failure> {
    let body: Body = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid("body"))?;
    let action = Action::parse(&body.action).ok_or(Failure::Invalid("action"))?;
    if body.request_ids.is_empty() {
        return Err(Failure::Invalid("request_ids"));
    }
    if body.request_ids.len() > MAX_ITEMS {
        return Err(Failure::LimitExceeded);
    }
    let mut seen = BTreeSet::new();
    let distinct = body.request_ids.into_iter().filter(|id| seen.insert(*id));
    Ok((action, distinct.collect()))
}

async fn one(signed: &SignedIn, (id, action): (Uuid, Action), actor: &str) -> ItemResult {
    let done = act(&signed.pool, (id, action), (actor, signed.clock.now())).await;
    let code = done.as_ref().err().map(code_of);
    if let Some(error) = done.err().filter(|_| code == Some("internal_error")) {
        tracing::error!(%error, "a bulk item failed");
    }
    ItemResult {
        request_id: id,
        ok: code.is_none(),
        code,
    }
}

/// `POST /api/ingestion/requests/bulk-actions`: `{action, request_ids}`; `200` with one result
/// per distinct id, `422 limit_exceeded` above 100 ids.
pub(crate) async fn bulk_route(
    State(signed): State<Arc<SignedIn>>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = operator(&parts.headers, &signed).await?;
    let bytes = to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    let (action, ids) = parsed(&bytes)?;
    let actor = format!("user:{user}");
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        results.push(one(&signed, (id, action), &actor).await);
    }
    Ok(private_json(StatusCode::OK, &Results { results }))
}
