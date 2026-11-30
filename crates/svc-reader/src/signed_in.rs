//! The signed-in routes under `/api/reader` that the gateway forwards after identity allowed the
//! session. The gateway's service token proves the stamped `X-User-Id`; the per-book decision is
//! identity's (`/internal/check`), and anything but an Allow refuses.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, patch, post};
use platform_service_token::{Verifier, bearer_token};
use platform_time::Clock;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::identity_link::{Decision, IdentityLink, PeerDown};
use crate::internal::copies_route;
use crate::package_store::PackageStore;
use crate::personal_routes::{
    annotations_export_route, delete_bookmark_route, delete_highlight_route, edit_highlight_route,
    export_route, notes_route, preferences_route, progress_route, save_preferences_route,
};
use crate::reading::{book_route, open_route};
use crate::reply::{Failure, private_json};
use crate::ticketed::{
    bookmarks_route, create_bookmark_route, create_highlight_route, highlights_route,
    progress_route as book_progress_route, put_progress_route, search_route,
};

const GATEWAY: &str = "gateway";
const READ: &str = "read";
const USER_ID: &str = "x-user-id";
const LONGEST_SLUG: usize = 200;

/// What the signed-in routes need: the database, the verifier of the gateway's token, the clock
/// and the link to identity.
pub struct SignedIn {
    pub pool: PgPool,
    pub packages: PackageStore,
    pub verifier: Verifier,
    pub clock: Box<dyn Clock + Send + Sync>,
    pub identity: IdentityLink,
}

/// The routes under `/api/reader`, ready to merge into the service router.
pub fn routes(signed: SignedIn) -> Router {
    Router::new()
        .merge(book_routes())
        .merge(own_data_routes())
        .with_state(Arc::new(signed))
}

/// Opening a book and what is kept while reading it (the ticket-gated routes).
fn book_routes() -> Router<Arc<SignedIn>> {
    Router::new()
        .route("/api/reader/books/{slug}/copy", get(copy_route))
        .route("/api/reader/books/{slug}/open", post(open_route))
        .route("/api/reader/tickets/{ticket_id}/book", get(book_route))
        .route("/api/reader/tickets/{ticket_id}/search", get(search_route))
        .route("/internal/copies", get(copies_route))
        .route(
            "/api/reader/books/{slug}/progress",
            get(book_progress_route).put(put_progress_route),
        )
        .route(
            "/api/reader/books/{slug}/bookmarks",
            get(bookmarks_route).post(create_bookmark_route),
        )
        .route(
            "/api/reader/books/{slug}/highlights",
            get(highlights_route).post(create_highlight_route),
        )
}

/// The routes over the user's own data that need the session only.
fn own_data_routes() -> Router<Arc<SignedIn>> {
    Router::new()
        .route(
            "/api/reader/highlights/{id}",
            patch(edit_highlight_route).delete(delete_highlight_route),
        )
        .route("/api/reader/bookmarks/{id}", delete(delete_bookmark_route))
        .route("/api/reader/me/notes", get(notes_route))
        .route(
            "/api/reader/me/annotations/export",
            get(annotations_export_route),
        )
        .route("/api/reader/me/progress", get(progress_route))
        .route("/api/reader/me/export", get(export_route))
        .route(
            "/api/reader/me/preferences",
            get(preferences_route).put(save_preferences_route),
        )
}

/// The service that sent a valid service token addressed to the reader.
pub(crate) fn caller_of(headers: &HeaderMap, signed: &SignedIn) -> Result<String, Failure> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token)
        .ok_or(Failure::ServiceToken)?;
    let caller = signed
        .verifier
        .verify(token, signed.clock.now())
        .map_err(|_| Failure::ServiceToken)?;
    Ok(caller.as_str().to_owned())
}

/// The user the gateway vouches for: a valid gateway token and a stamped user id.
pub(crate) fn viewer(headers: &HeaderMap, signed: &SignedIn) -> Result<Uuid, Failure> {
    if caller_of(headers, signed)? != GATEWAY {
        return Err(Failure::ServiceToken);
    }
    headers
        .get(USER_ID)
        .and_then(|value| value.to_str().ok())
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(Failure::Unauthenticated)
}

/// Refuses with `forbidden` unless identity allows the scope on the book; a book reason looks
/// like an unknown book, and an unanswered check is a 503, never an allow.
pub(crate) async fn allowed(
    signed: &SignedIn,
    question: (Uuid, &str, Uuid),
) -> Result<(), Failure> {
    match signed.identity.check(question, signed.clock.now()).await {
        Ok(Decision::Allow) => Ok(()),
        Ok(Decision::Deny(reason)) if hides_book(&reason) => Err(Failure::NotFound),
        Ok(Decision::Deny(_)) => Err(Failure::Forbidden),
        Err(PeerDown) => Err(Failure::PeerUnavailable),
    }
}

fn hides_book(reason: &str) -> bool {
    matches!(reason, "book_not_published" | "book_deleted")
}

#[derive(Serialize)]
struct CopyState {
    state: String,
    version_id: Uuid,
}

/// The copy a reader would get for the slug: the Ready one, else the newest Building or Failed.
pub(crate) async fn current_copy(
    pool: &PgPool,
    slug: &str,
) -> Result<Option<(Uuid, Uuid, String)>, Failure> {
    if slug.is_empty() || slug.len() > LONGEST_SLUG {
        return Ok(None);
    }
    Ok(sqlx::query_as(
        "select book_id, version_id, state from reading_copies
         where slug = $1 and state <> 'withdrawn'
         order by (state = 'ready') desc, created_at desc limit 1",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await?)
}

/// `GET /api/reader/books/{slug}/copy`: `{state, version_id}` for the "still building" screen.
async fn copy_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let (book, version_id, state) = current_copy(&signed.pool, &slug)
        .await?
        .ok_or(Failure::NotFound)?;
    allowed(&signed, (user, READ, book)).await?;
    Ok(private_json(
        StatusCode::OK,
        &CopyState { state, version_id },
    ))
}
