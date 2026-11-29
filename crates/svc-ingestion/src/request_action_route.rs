//! The HTTP side of `POST /api/ingestion/requests/{id}/actions/{action}`.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use crate::reply::{Failure, private_json};
use crate::request_actions::{Action, ActionError, act};
use crate::request_reads::load;
use crate::requests::RequestError;
use crate::signed_in::{SignedIn, operator};

/// The most an action body may be: it holds one flag.
const MAX_BODY: usize = 1_024;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(default)]
    force_generate: bool,
}

/// The optional body: nothing, or `{"force_generate": false}`. Forced generation marks the
/// curated document `forced` and is not built, so `true` is refused.
fn options(body: &[u8]) -> Result<(), Failure> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    let parsed: Options = serde_json::from_slice(body).map_err(|_| Failure::Invalid("body"))?;
    if parsed.force_generate {
        return Err(Failure::Invalid("force_generate"));
    }
    Ok(())
}

pub(crate) fn failure(error: ActionError) -> Failure {
    match error {
        ActionError::Request(RequestError::NotFound) => Failure::NotFound,
        ActionError::Request(RequestError::NotAllowed { allowed, .. }) => {
            Failure::InvalidTransition(allowed)
        }
        ActionError::Request(RequestError::ActiveRequestExists) => Failure::Conflict(None),
        error @ (ActionError::Request(_)
        | ActionError::Queue(_)
        | ActionError::Sql(_)
        | ActionError::NoJob) => {
            tracing::error!(%error, "a request action failed");
            Failure::Internal
        }
    }
}

/// `POST /api/ingestion/requests/{id}/actions/{action}` with `action` one of `cancel`, `retry`
/// and `discard` (`reprocess` is not built): `200` with the request, `409 invalid_transition`
/// with `details.allowed` when the state forbids it.
pub(crate) async fn action_route(
    State(signed): State<Arc<SignedIn>>,
    Path((id, name)): Path<(Uuid, String)>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = operator(&parts.headers, &signed).await?;
    let body = to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    options(&body)?;
    let action = Action::parse(&name).ok_or(Failure::Invalid("action"))?;
    let actor = format!("user:{user}");
    act(&signed.pool, (id, action), (&actor, signed.clock.now()))
        .await
        .map_err(failure)?;
    let view = load(&signed.pool, id).await?.ok_or(Failure::NotFound)?;
    Ok(private_json(StatusCode::OK, &view))
}
