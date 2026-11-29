//! The signed-in routes under `/api/ingestion` that the gateway forwards after identity proved
//! the session. The gateway's service token proves the stamped `X-User-Id`; the `operate` scope
//! is identity's decision (`/internal/check`), and anything but an Allow refuses.

use std::sync::Arc;

use axum::Router;
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::routing::{get, post};
use platform_service_token::{Verifier, bearer_token};
use platform_time::Clock;
use sqlx::PgPool;
use uuid::Uuid;

use crate::console::summary_route;
use crate::identity_link::{Decision, IdentityLink, PeerDown};
use crate::job_actions::{cancel_route, retry_route};
use crate::job_reads::{attempts_route, audit_route, job_route, jobs_route, request_log_route};
use crate::reply::Failure;
use crate::request_action_route::action_route;
use crate::request_bulk::bulk_route;
use crate::request_post::create_route;
use crate::request_reads::{list_route, one_route};
use crate::review_reads::{document_route, review_route};

const GATEWAY: &str = "gateway";
const OPERATE: &str = "operate";
const USER_ID: &str = "x-user-id";

/// What the signed-in routes need: the database, the verifier of the gateway's token, the clock
/// and the link to identity.
pub struct SignedIn {
    pub pool: PgPool,
    pub verifier: Verifier,
    pub clock: Box<dyn Clock + Send + Sync>,
    pub identity: IdentityLink,
    /// The hosts a source address may name; none means no address is accepted.
    pub source_hosts: Vec<String>,
}

/// The routes under `/api/ingestion`, ready to merge into the service router.
pub fn routes(signed: SignedIn) -> Router {
    Router::new()
        .route(
            "/api/ingestion/requests",
            get(list_route).post(create_route),
        )
        .route("/api/ingestion/requests/bulk-actions", post(bulk_route))
        .route("/api/ingestion/requests/{id}", get(one_route))
        .route("/api/ingestion/requests/{id}/log", get(request_log_route))
        .route("/api/ingestion/requests/{id}/document", get(document_route))
        .route("/api/ingestion/requests/{id}/review", get(review_route))
        .route("/api/ingestion/console/summary", get(summary_route))
        .route("/api/ingestion/jobs", get(jobs_route))
        .route("/api/ingestion/jobs/{id}", get(job_route))
        .route("/api/ingestion/jobs/{id}/attempts", get(attempts_route))
        .route("/api/ingestion/jobs/{id}/cancel", post(cancel_route))
        .route("/api/ingestion/jobs/{id}/retry", post(retry_route))
        .route("/api/ingestion/audit", get(audit_route))
        .route(
            "/api/ingestion/requests/{id}/actions/{action}",
            post(action_route),
        )
        .with_state(Arc::new(signed))
}

/// The user the gateway vouches for: a valid gateway token and a stamped user id.
pub(crate) fn viewer(headers: &HeaderMap, signed: &SignedIn) -> Result<Uuid, Failure> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token)
        .ok_or(Failure::ServiceToken)?;
    let caller = signed
        .verifier
        .verify(token, signed.clock.now())
        .map_err(|_| Failure::ServiceToken)?;
    if caller.as_str() != GATEWAY {
        return Err(Failure::ServiceToken);
    }
    headers
        .get(USER_ID)
        .and_then(|value| value.to_str().ok())
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(Failure::Unauthenticated)
}

/// The operator the gateway vouches for: `viewer`, and identity allows `operate`. An unanswered
/// check is a 503, never an allow.
pub(crate) async fn operator(headers: &HeaderMap, signed: &SignedIn) -> Result<Uuid, Failure> {
    let user = viewer(headers, signed)?;
    match signed
        .identity
        .check((user, OPERATE), signed.clock.now())
        .await
    {
        Ok(Decision::Allow) => Ok(user),
        Ok(Decision::Deny(_)) => Err(Failure::Forbidden),
        Err(PeerDown) => Err(Failure::PeerUnavailable),
    }
}
