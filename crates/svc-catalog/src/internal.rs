//! The internal routes (`/internal/...`): only a service with a valid service token may call them,
//! and each route names the callers it serves. Here: the staged upload and the publish call of
//! ingestion (D-121, REQ-CAT-022); the reads of other services are in `internal_reads`, matching
//! and the Kindle status in `internal_writes`.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use platform_config::{ConfigSource, read_peer_keys};
use platform_service_token::{
    KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, Verifier, bearer_token,
};
use platform_time::Clock;
use sqlx::PgPool;
use uuid::Uuid;

use crate::blobs::{BlobId, BlobStore};
use crate::cover;
use crate::epub::{self, MAX_EPUB_BYTES};
use crate::intake::{Intake, IntakeError, PublishBody};
use crate::preview;
use crate::publish::{self, Asset, Call, Outcome, PublishError};
use crate::reply::{CatalogCode, Failure, internal_json};
use crate::{internal_reads, internal_writes};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// A staged file is at most the largest artifact (the EPUB, 50 MiB).
const MAX_STAGED_BYTES: usize = MAX_EPUB_BYTES;
const MAX_METADATA_BYTES: usize = 1024 * 1024;
const INGESTION: &[&str] = &["ingestion"];

/// What the internal routes need: the database, the blob store, the token verifier and the clock
/// the token window is checked against.
pub struct Internal {
    pub pool: PgPool,
    pub blobs: BlobStore,
    pub verifier: Verifier,
    pub clock: Box<dyn Clock + Send + Sync>,
}

/// The verifier of tokens addressed to catalog, with the peer keys of `ELIBRARY_SERVICE_CALLERS`
/// (D-101).
///
/// # Errors
/// A malformed entry, an unreadable key file or a bad key.
pub fn peer_verifier(source: &impl ConfigSource) -> Result<Verifier, BuildError> {
    let mut ring = KeyRing::default();
    for peer in read_peer_keys(source)? {
        let owner = KeyOwner {
            service: ServiceName::parse(&peer.service)?,
            id: KeyId(peer.key_id),
        };
        ring = ring.with(owner, SigningKey::from_hex(peer.secret.expose())?);
    }
    Ok(Verifier::new(ServiceName::parse("catalog")?, ring))
}

pub(crate) fn routes(internal: Internal) -> Router {
    let internal = Arc::new(internal);
    Router::new()
        .route("/internal/books/{id}/staged/{sha256}", put(stage_route))
        .route("/internal/books/{id}/versions", post(publish_route))
        .with_state(Arc::clone(&internal))
        .merge(internal_reads::routes(Arc::clone(&internal)))
        .merge(internal_writes::routes(internal))
}

/// Refuses a request without a valid token or from a caller the route does not serve.
pub(crate) fn caller_only(
    headers: &HeaderMap,
    internal: &Internal,
    allowed: &[&str],
) -> Result<(), Failure> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token)
        .ok_or(Failure::ServiceToken)?;
    let caller = internal
        .verifier
        .verify(token, internal.clock.now())
        .map_err(|_| Failure::ServiceToken)?;
    allowed
        .contains(&caller.as_str())
        .then_some(())
        .ok_or(Failure::ServiceToken)
}

/// A UUID path or query parameter; `field` names it in the refusal.
pub(crate) fn uuid_param(text: &str, field: &'static str) -> Result<Uuid, Failure> {
    Uuid::parse_str(text).map_err(|_| Failure::Invalid(field))
}

pub(crate) async fn read_body(body: Body, limit: usize) -> Result<Bytes, Failure> {
    // why: a read error other than the limit is a broken connection; either way nothing is stored.
    axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| Failure::BodyTooLarge)
}

/// `PUT /internal/books/{id}/staged/{sha256}`: stores the raw bytes when they hash to the path's
/// SHA-256. Write-once and idempotent; a staged file no version names is removed by the orphan sweep after 24 h.
async fn stage_route(
    State(internal): State<Arc<Internal>>,
    Path((id, sha256)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    caller_only(&parts.headers, &internal, INGESTION)?;
    uuid_param(&id, "id")?;
    let declared = BlobId::parse(&sha256).ok_or(Failure::Invalid("sha256"))?;
    let bytes = read_body(body, MAX_STAGED_BYTES).await?;
    if bytes.is_empty() || BlobId::of(&bytes) != declared {
        return Err(Failure::Catalog(CatalogCode::InvalidArtifact));
    }
    internal.blobs.put(&bytes).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /internal/books/{id}/versions`: publishes a gate-passing build (state-machines.md,
/// "publish (intake)"). `201` with the new version, `200` with the same body on a replay.
async fn publish_route(
    State(internal): State<Arc<Internal>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    caller_only(&parts.headers, &internal, INGESTION)?;
    let book_id = uuid_param(&id, "id")?;
    let intake = parse_intake(&read_body(body, MAX_METADATA_BYTES).await?)?;
    if let Some(found) = publish::existing(&internal.pool, book_id, &intake.build_hash).await? {
        return Ok(internal_json(StatusCode::OK, &found));
    }
    let assets = verified_assets(&internal.blobs, &intake).await?;
    let call = Call {
        book_id,
        intake: &intake,
        assets: &assets,
        blobs: &internal.blobs,
        now: internal.clock.now(),
    };
    match publish::publish(&internal.pool, &call).await {
        Ok(Outcome::Created(made)) => Ok(internal_json(StatusCode::CREATED, &made)),
        Ok(Outcome::Replayed(found)) => Ok(internal_json(StatusCode::OK, &found)),
        Err(PublishError::SlugTaken) => Err(Failure::Catalog(CatalogCode::SlugTaken)),
        Err(PublishError::BookDeleted) => Err(Failure::InvalidTransition),
        Err(PublishError::SourceTaken) => Err(Failure::Conflict),
        Err(PublishError::ArtifactGone) => Err(refused()),
        Err(PublishError::Database(error)) => Err(error.into()),
        Err(PublishError::Disk(error)) => Err(error.into()),
    }
}

fn parse_intake(bytes: &Bytes) -> Result<Intake, Failure> {
    let body: PublishBody = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid("body"))?;
    Intake::parse(body).map_err(|error| match error {
        IntakeError::Invalid(field) => Failure::Invalid(field),
        IntakeError::NoCredit => Failure::Catalog(CatalogCode::NoCredit),
    })
}

fn refused() -> Failure {
    Failure::Catalog(CatalogCode::InvalidArtifact)
}

/// Reads each staged artifact and checks it; the sanitized preview is stored as its own blob.
async fn verified_assets(blobs: &BlobStore, intake: &Intake) -> Result<Vec<Asset>, Failure> {
    let mut assets = vec![epub_asset(blobs, &intake.epub).await?];
    if let Some(id) = &intake.cover {
        assets.push(cover_asset(blobs, id).await?);
    }
    assets.push(preview_asset(blobs, &intake.preview).await?);
    Ok(assets)
}

async fn epub_asset(blobs: &BlobStore, id: &BlobId) -> Result<Asset, Failure> {
    let bytes = staged(blobs, id).await?;
    let book = epub::validate(&bytes, id).map_err(|_| refused())?;
    Ok(Asset {
        kind: "epub",
        sha256: book.sha256,
        size_bytes: size(bytes.len())?,
        media_type: "application/epub+zip",
    })
}

async fn cover_asset(blobs: &BlobStore, id: &BlobId) -> Result<Asset, Failure> {
    let bytes = staged(blobs, id).await?;
    let image = cover::validate(&bytes).map_err(|_| refused())?;
    Ok(Asset {
        kind: "cover",
        sha256: id.clone(),
        size_bytes: size(bytes.len())?,
        media_type: image.kind.media_type(),
    })
}

/// The stored preview is the sanitized output under its own hash; an empty result is refused.
async fn preview_asset(blobs: &BlobStore, id: &BlobId) -> Result<Asset, Failure> {
    let raw = staged(blobs, id).await?;
    let sample = preview::validate(&raw, id).map_err(|_| refused())?;
    if sample.as_bytes().is_empty() {
        return Err(refused());
    }
    Ok(Asset {
        kind: "preview",
        sha256: blobs.put(sample.as_bytes()).await?,
        size_bytes: size(sample.as_bytes().len())?,
        media_type: "text/html; charset=utf-8",
    })
}

/// The staged bytes; an artifact that was never staged is refused like a bad one.
async fn staged(blobs: &BlobStore, id: &BlobId) -> Result<Vec<u8>, Failure> {
    blobs.read(id).await?.ok_or_else(refused)
}

fn size(len: usize) -> Result<i64, Failure> {
    i64::try_from(len).map_err(|_| Failure::Internal)
}
