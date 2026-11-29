//! The signed-in routes under `/api/catalog` that the gateway forwards after identity allowed the
//! session: the Kindle send and the user's own Kindle requests (REQ-CAT-029, INV-CAT-029), and the
//! Files tab and EPUB download in `files`. The
//! gateway's service token proves the stamped `X-User-Id`; the per-book decision is identity's
//! (`/internal/check`), and anything but an Allow refuses.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use platform_service_token::{Verifier, bearer_token};
use platform_time::Clock;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::blobs::BlobStore;
use crate::epub::MAX_EPUB_BYTES;
use crate::files;
use crate::identity_link::{Decision, IdentityLink, PeerDown};
use crate::internal::read_body;
use crate::kindle_requests::{self, CreateError, Created, NewRequest, Target};
use crate::reply::{CatalogCode, Failure, private_json};
use crate::slug::SlugParam;

const GATEWAY: &str = "gateway";
const KINDLE: &str = "kindle";
const USER_ID: &str = "x-user-id";
const REQUEST_ID: &str = "x-request-id";
const IDEMPOTENCY_KEY: &str = "idempotency-key";
const MAX_KEY_LEN: usize = 200;
const MAX_SEND_BYTES: usize = 4 * 1024;
/// Identity keeps at most 5 Kindle addresses, numbered from 0.
const MAX_ADDRESS_INDEX: i64 = 4;
/// The Kindle mail limit; intake caps every EPUB at the same size, so this only guards a change
/// of either.
const MAX_KINDLE_BYTES: usize = MAX_EPUB_BYTES;

/// What the signed-in routes need: the database, the blob store, the verifier of the gateway's
/// token, the clock and the link to identity.
pub struct SignedIn {
    pub pool: PgPool,
    pub blobs: BlobStore,
    pub verifier: Verifier,
    pub clock: Box<dyn Clock + Send + Sync>,
    pub identity: IdentityLink,
}

pub(crate) fn routes(signed: SignedIn) -> Router {
    Router::new()
        .route("/api/catalog/books/{slug}/kindle", post(send_route))
        .route("/api/catalog/books/{slug}/kindle-requests", get(list_route))
        .merge(files::routes())
        .merge(crate::manage::routes())
        .merge(crate::shelf::routes())
        .merge(crate::preview_route::routes())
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
    text(headers, USER_ID)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(Failure::Unauthenticated)
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The `Idempotency-Key`: 1 to 200 visible ASCII characters.
fn idempotency_key(headers: &HeaderMap) -> Result<&str, Failure> {
    text(headers, IDEMPOTENCY_KEY)
        .filter(|key| {
            (1..=MAX_KEY_LEN).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or(Failure::Invalid("Idempotency-Key"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendBody {
    address_index: i64,
}

fn address_index(bytes: &[u8]) -> Result<i16, Failure> {
    let body: SendBody = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid("body"))?;
    (0..=MAX_ADDRESS_INDEX)
        .contains(&body.address_index)
        .then(|| i16::try_from(body.address_index).ok())
        .flatten()
        .ok_or(Failure::Invalid("address_index"))
}

/// The visible book at this slug; an old slug, archived, deleted and unknown are one 404.
async fn target_of(pool: &PgPool, slug: &str) -> Result<Target, Failure> {
    let slug = SlugParam::parse(slug).ok_or(Failure::NotFound)?;
    kindle_requests::target(pool, &slug)
        .await?
        .ok_or(Failure::NotFound)
}

/// Whether identity allows the scope on the book for the user: a book reason is a 404 and an
/// unanswered check is a 503, never an allow.
pub(crate) async fn may(signed: &SignedIn, question: (Uuid, &str, Uuid)) -> Result<bool, Failure> {
    match signed.identity.check(question, signed.clock.now()).await {
        Ok(Decision::Allow) => Ok(true),
        Ok(Decision::Deny(reason)) if hides_book(&reason) => Err(Failure::NotFound),
        Ok(Decision::Deny(_)) => Ok(false),
        Err(PeerDown) => Err(Failure::PeerUnavailable),
    }
}

/// Refuses with `forbidden` unless identity allows the scope on the book.
pub(crate) async fn allowed(
    signed: &SignedIn,
    question: (Uuid, &str, Uuid),
) -> Result<(), Failure> {
    if may(signed, question).await? {
        Ok(())
    } else {
        Err(Failure::Forbidden)
    }
}

/// Book reasons look like an unknown book (identity contract, deny reasons); the rest are 403.
fn hides_book(reason: &str) -> bool {
    matches!(reason, "book_not_published" | "book_deleted")
}

#[derive(Serialize)]
struct Accepted {
    request_id: Uuid,
}

/// `POST /api/catalog/books/{slug}/kindle`: `202 {request_id}`; a replay of the same key answers
/// the first request's id.
async fn send_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = viewer(&parts.headers, &signed)?;
    let key = idempotency_key(&parts.headers)?;
    let index = address_index(&read_body(body, MAX_SEND_BYTES).await?)?;
    let target = target_of(&signed.pool, &slug).await?;
    allowed(&signed, (user, KINDLE, target.book_id)).await?;
    let new = NewRequest {
        user_id: user,
        target: &target,
        address_index: index,
        idempotency_key: key,
        request_id: text(&parts.headers, REQUEST_ID).filter(|id| id.len() <= 64),
        now: signed.clock.now(),
    };
    if let Some(earlier) = kindle_requests::replayed(&signed.pool, &new)
        .await
        .map_err(create_failure)?
    {
        return Ok(accepted(earlier));
    }
    sendable(&signed, &new).await?;
    let created = kindle_requests::create(&signed.pool, &new)
        .await
        .map_err(create_failure)?;
    Ok(accepted(created))
}

/// The file fits a Kindle mail and the user has an address at the index.
async fn sendable(signed: &SignedIn, new: &NewRequest<'_>) -> Result<(), Failure> {
    let not_available = || Failure::Catalog(CatalogCode::KindleNotAvailable);
    if usize::try_from(new.target.epub_bytes).map_or(true, |size| size > MAX_KINDLE_BYTES) {
        return Err(not_available());
    }
    let count = signed
        .identity
        .kindle_addresses(new.user_id, signed.clock.now())
        .await
        .map_err(|PeerDown| Failure::PeerUnavailable)?
        .ok_or(Failure::Forbidden)?;
    let index = usize::try_from(new.address_index).map_err(|_| not_available())?;
    if index < count {
        Ok(())
    } else {
        Err(not_available())
    }
}

fn accepted(created: Created) -> Response {
    let (Created::New(id) | Created::Replayed(id)) = created;
    private_json(StatusCode::ACCEPTED, &Accepted { request_id: id })
}

fn create_failure(error: CreateError) -> Failure {
    match error {
        CreateError::KeyReused => Failure::IdempotencyConflict,
        CreateError::RateLimited(wait) => Failure::RateLimited(wait),
        CreateError::Database(error) => error.into(),
    }
}

#[derive(Serialize)]
struct Requests {
    items: Vec<kindle_requests::Item>,
}

/// `GET /api/catalog/books/{slug}/kindle-requests`: the user's own requests for this book, newest
/// first, with the status notify reported. Reads only.
async fn list_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let target = target_of(&signed.pool, &slug).await?;
    allowed(&signed, (user, KINDLE, target.book_id)).await?;
    let items = kindle_requests::own(&signed.pool, user, target.book_id).await?;
    Ok(private_json(StatusCode::OK, &Requests { items }))
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderName, HeaderValue};

    use super::{address_index, hides_book, idempotency_key};

    #[test]
    fn address_index_is_zero_to_four_and_nothing_else_is_accepted() {
        let good = [
            (br#"{"address_index":0}"#.as_slice(), 0),
            (br#"{"address_index":4}"#, 4),
        ];
        assert!(
            good.iter()
                .all(|(body, want)| address_index(body).ok() == Some(*want))
        );
        let bad: [&[u8]; 5] = [
            br#"{"address_index":5}"#,
            br#"{"address_index":-1}"#,
            br#"{"address_index":"0"}"#,
            br#"{"address_index":0,"to":"x@kindle.com"}"#,
            b"{}",
        ];
        assert!(bad.iter().all(|body| address_index(body).is_err()));
    }

    fn with(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let name = HeaderName::from_static("idempotency-key");
        headers.extend(HeaderValue::from_str(value).ok().map(|value| (name, value)));
        headers
    }

    #[test]
    fn idempotency_key_is_required_and_bounded() {
        assert!(idempotency_key(&with("k-1")).is_ok());
        assert!(idempotency_key(&with(&"k".repeat(200))).is_ok());
        assert!(idempotency_key(&with(&"k".repeat(201))).is_err());
        assert!(idempotency_key(&with("a b")).is_err());
        assert!(idempotency_key(&HeaderMap::new()).is_err());
    }

    #[test]
    fn book_reasons_hide_the_book_and_other_reasons_forbid() {
        assert!(hides_book("book_deleted") && hides_book("book_not_published"));
        assert!(!hides_book("no_scope") && !hides_book("account_inactive"));
    }
}
