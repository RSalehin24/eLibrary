//! The other internal calls (catalog contract, "Internal routes"): duplicate matching for
//! ingestion and the Kindle status reported by notify.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;

use crate::internal::{Internal, caller_only, read_body, uuid_param};
use crate::kindle::{self, Delivery, ReportError, StatusBody};
use crate::matching::{self, MatchBody, Probe};
use crate::reply::{Failure, internal_json};

const MATCH_CALLERS: &[&str] = &["ingestion"];
const STATUS_CALLERS: &[&str] = &["notify"];
/// Up to 100 authors and 100 translators of a few hundred bytes each.
const MAX_MATCH_BYTES: usize = 256 * 1024;
const MAX_STATUS_BYTES: usize = 4 * 1024;

pub(crate) fn routes(internal: Arc<Internal>) -> Router {
    Router::new()
        .route("/internal/books/match", post(match_route))
        .route(
            "/internal/kindle-requests/{request_id}/status",
            post(status_route),
        )
        .with_state(internal)
}

/// `POST /internal/books/match`: `{normalizer_version, exact, near, truncated}`.
async fn match_route(
    State(internal): State<Arc<Internal>>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    caller_only(&parts.headers, &internal, MATCH_CALLERS)?;
    let bytes = read_body(body, MAX_MATCH_BYTES).await?;
    let body: MatchBody = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid("body"))?;
    let probe = Probe::parse(body).map_err(Failure::Invalid)?;
    let matches = matching::candidates(&internal.pool, &probe).await?;
    Ok(internal_json(StatusCode::OK, &matches))
}

/// `POST /internal/kindle-requests/{request_id}/status`: the stored status after the report.
async fn status_route(
    State(internal): State<Arc<Internal>>,
    Path(request_id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    caller_only(&parts.headers, &internal, STATUS_CALLERS)?;
    let request_id = uuid_param(&request_id, "request_id")?;
    let bytes = read_body(body, MAX_STATUS_BYTES).await?;
    let body: StatusBody = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid("body"))?;
    let report = kindle::Report::parse(&body).map_err(Failure::Invalid)?;
    let delivery = Delivery {
        request_id,
        report: &report,
        now: internal.clock.now(),
    };
    match kindle::apply(&internal.pool, &delivery).await {
        Ok(stored) => Ok(internal_json(StatusCode::OK, &stored)),
        Err(ReportError::Unknown) => Err(Failure::NoKindleRequest),
        Err(ReportError::FinalStatus) => Err(Failure::FinalStatus),
        Err(ReportError::Database(error)) => Err(error.into()),
    }
}
