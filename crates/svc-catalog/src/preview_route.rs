//! `GET /api/catalog/books/{slug}/preview` (catalog contract, "Signed-in reader surface"): the
//! book's public metadata and the stored preview, for a session whose identity decision allows
//! `preview` on the book. The preview is the sanitized artifact the intake stored (never the
//! full text), marked `noindex`; a book with no preview text answers `preview: null`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::header::HeaderName;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::blobs::BlobId;
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, allowed, viewer};
use crate::slug::SlugParam;
use crate::store::{self, Lookup};

const SCOPE: &str = "preview";
const NOINDEX: HeaderName = HeaderName::from_static("x-robots-tag");

pub(crate) fn routes() -> axum::Router<Arc<SignedIn>> {
    axum::Router::new().route(
        "/api/catalog/books/{slug}/preview",
        axum::routing::get(preview_route),
    )
}

/// The stored preview of the visible book's current version: its hash, when it has one.
async fn stored(pool: &PgPool, book: Uuid) -> Result<Option<BlobId>, sqlx::Error> {
    let sha: Option<String> = sqlx::query_scalar(
        "select a.sha256 from visible_books v
           join assets a on a.version_id = v.version_id and a.kind = 'preview'
          where v.book_id = $1",
    )
    .bind(book)
    .fetch_optional(pool)
    .await?;
    Ok(sha.and_then(|text| BlobId::parse(&text)))
}

async fn preview_html(signed: &SignedIn, book: Uuid) -> Result<Option<String>, Failure> {
    let Some(blob) = stored(&signed.pool, book).await? else {
        return Ok(None);
    };
    // why: a missing or altered blob is a server fault, never an empty preview (REQ-CAT-032).
    let bytes = signed.blobs.read(&blob).await?.ok_or(Failure::Internal)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// `GET /api/catalog/books/{slug}/preview`.
async fn preview_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let slug = SlugParam::parse(&slug).ok_or(Failure::NotFound)?;
    let Lookup::Found(detail) = store::by_slug(&signed.pool, &slug).await? else {
        return Err(Failure::NotFound);
    };
    allowed(&signed, (user, SCOPE, detail.card.id)).await?;
    let html = preview_html(&signed, detail.card.id).await?;
    let mut body = serde_json::to_value(&*detail).map_err(|_| Failure::Internal)?;
    if let Value::Object(map) = &mut body {
        map.insert(
            "preview".to_owned(),
            json!(html.map(|h| json!({ "html": h }))),
        );
    }
    let mut response = private_json(StatusCode::OK, &body);
    response
        .headers_mut()
        .insert(NOINDEX, HeaderValue::from_static("noindex"));
    Ok(response)
}
