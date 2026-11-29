//! The HTTP side of `POST /api/ingestion/requests`: validates the body and the
//! `Idempotency-Key`, canonicalizes the source address, and answers with the request.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use crate::reply::{Failure, private_json};
use crate::request_create::{Ask, Created, active_for, start};
use crate::request_reads::load;
use crate::signed_in::{SignedIn, operator};
use crate::source_url::canonicalize;

const IDEMPOTENCY_KEY: &str = "idempotency-key";
const LONGEST_KEY: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    source_url: Option<String>,
    title: Option<String>,
}

fn key_of(headers: &HeaderMap) -> Result<&str, Failure> {
    let key = headers
        .get(IDEMPOTENCY_KEY)
        .and_then(|value| value.to_str().ok())
        .ok_or(Failure::Invalid("Idempotency-Key"))?;
    let fine =
        !key.is_empty() && key.len() <= LONGEST_KEY && key.chars().all(|c| c.is_ascii_graphic());
    if fine {
        Ok(key)
    } else {
        Err(Failure::Invalid("Idempotency-Key"))
    }
}

/// The canonical source key of the body. A title alone needs the source mirror, which does not
/// exist yet, so it is refused as an invalid `title`.
fn source_key(body: &[u8], hosts: &[String]) -> Result<String, Failure> {
    let parsed: Body = serde_json::from_slice(body).map_err(|_| Failure::Invalid("body"))?;
    match (parsed.source_url, parsed.title) {
        (Some(url), None) => canonicalize(&url, hosts).map_err(|_| Failure::Invalid("source_url")),
        (None, Some(_)) => Err(Failure::Invalid("title")),
        (Some(_), Some(_)) => Err(Failure::Invalid("body")),
        (None, None) => Err(Failure::Invalid("source_url")),
    }
}

async fn answer(signed: &SignedIn, id: Uuid, status: StatusCode) -> Result<Response, Failure> {
    let view = load(&signed.pool, id).await?.ok_or(Failure::Internal)?;
    Ok(private_json(status, &view))
}

/// `POST /api/ingestion/requests`: `201` with the new request, `200` with the first one for a
/// repeated key and source, `409 conflict` while another request for the source is active,
/// `409 idempotency_conflict` for a key used with another source.
pub(crate) async fn create_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    let user = operator(&headers, &signed).await?;
    let key = key_of(&headers)?;
    let url_key = source_key(&body, &signed.source_hosts)?;
    let actor = format!("user:{user}");
    let ask = Ask {
        actor: &actor,
        key,
        url_key: &url_key,
    };
    let created = start(&signed.pool, &ask, signed.clock.now())
        .await
        .map_err(|error| {
            tracing::error!(%error, "creating a request failed");
            Failure::QueueUnavailable
        })?;
    match created {
        Created::New(id) => answer(&signed, id, StatusCode::CREATED).await,
        Created::Replayed(id) => answer(&signed, id, StatusCode::OK).await,
        Created::KeyReused => Err(Failure::IdempotencyConflict),
        Created::Busy => Err(Failure::Conflict(active_for(&signed.pool, &url_key).await?)),
    }
}
