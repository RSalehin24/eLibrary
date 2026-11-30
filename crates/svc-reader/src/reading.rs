//! Opening a book and fetching it (reader contract, "Opening and the book"): `open` asks identity
//! to decide and mint a ticket, the book route verifies it with identity every time (D-37) and
//! serves the package file. Every step leaves an `opens` row (INV-RDR-011).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use platform_time::Instant;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::hash::sha256_hex;
use crate::identity_link::{MintError, Minted, TicketCheck, TicketDenial, Verified};
use crate::opens::{self, Open, Outcome};
use crate::reply::{Failure, ReaderCode, private_json};
use crate::signed_in::{SignedIn, allowed, current_copy, viewer};

const READ: &str = "read";
const TICKET_HEADER: &str = "x-reader-ticket";
/// No script, no external load, no embedding: the package is data, never a page.
const CSP: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

type Shared = State<Arc<SignedIn>>;

#[derive(Serialize)]
struct BookRef {
    id: Uuid,
    slug: String,
    title: String,
}

#[derive(Serialize)]
struct Opened {
    ticket: String,
    ticket_id: Uuid,
    expires_at: String,
    version_id: Uuid,
    book: BookRef,
}

/// One open or redemption in progress: who, which copy, when.
struct Attempt<'a> {
    signed: &'a SignedIn,
    user: Uuid,
    book: Uuid,
    version: Uuid,
    now: Instant,
}

impl Attempt<'_> {
    /// Writes the audit row; `link` is the ticket handle and the reason, when there are any.
    async fn record(
        &self,
        outcome: Outcome,
        link: (Option<Uuid>, Option<&str>),
    ) -> Result<(), Failure> {
        let open = Open {
            user: self.user,
            book: self.book,
            version: self.version,
            ticket: link.0,
            outcome,
            reason: link.1,
        };
        Ok(opens::record(&self.signed.pool, open, self.now).await?)
    }
}

/// `POST /api/reader/books/{slug}/open`: decide and mint.
pub(crate) async fn open_route(
    State(signed): Shared,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let (book, version, state) = current_copy(&signed.pool, &slug)
        .await?
        .ok_or(Failure::NotFound)?;
    let now = signed.clock.now();
    if let Some(wait) = opens::wait_for(&signed.pool, user, now).await? {
        return Err(Failure::RateLimited(wait));
    }
    let attempt = Attempt {
        signed: &signed,
        user,
        book,
        version,
        now,
    };
    if state != "ready" {
        return Err(not_ready(&attempt, &state).await);
    }
    let minted = mint(&attempt).await?;
    let opened = opened(&attempt, minted, slug).await?;
    Ok(private_json(StatusCode::OK, &opened))
}

/// The refusal for a copy that is Building or Failed; an unauthorised user is refused first, so
/// the build state is not shown to them.
async fn not_ready(attempt: &Attempt<'_>, state: &str) -> Failure {
    let question = (attempt.user, READ, attempt.book);
    if let Err(refused) = allowed(attempt.signed, question).await {
        return refused;
    }
    match attempt
        .record(Outcome::CopyUnavailable, (None, Some(state)))
        .await
    {
        Ok(()) => Failure::Reader(ReaderCode::CopyUnavailable),
        Err(failure) => failure,
    }
}

async fn mint(attempt: &Attempt<'_>) -> Result<Minted, Failure> {
    let ids = (attempt.user, attempt.book, attempt.version);
    match attempt.signed.identity.mint(ids, attempt.now).await {
        Ok(minted) => {
            let ticket = Some(minted.ticket_id);
            attempt
                .record(Outcome::TicketIssued, (ticket, None))
                .await?;
            Ok(minted)
        }
        Err(MintError::Denied(reason)) => {
            attempt
                .record(Outcome::Denied, (None, Some(&reason)))
                .await?;
            Err(denial(&reason))
        }
        Err(MintError::Down(_)) => Err(Failure::PeerUnavailable),
    }
}

async fn opened(attempt: &Attempt<'_>, minted: Minted, slug: String) -> Result<Opened, Failure> {
    let pool = &attempt.signed.pool;
    let title: Option<String> = sqlx::query_scalar(
        "select title from reading_copies where book_id = $1 and version_id = $2",
    )
    .bind(attempt.book)
    .bind(attempt.version)
    .fetch_one(pool)
    .await?;
    Ok(Opened {
        ticket: format!("{}.{}", minted.ticket_id, minted.ticket),
        ticket_id: minted.ticket_id,
        expires_at: rfc3339(pool, minted.expires_at).await?,
        version_id: attempt.version,
        book: BookRef {
            id: attempt.book,
            slug,
            title: title.unwrap_or_default(),
        },
    })
}

/// The failure for a refused mint: a book reason looks like an unknown book.
fn denial(reason: &str) -> Failure {
    match reason {
        "book_not_published" | "book_deleted" => Failure::NotFound,
        "read_once_consumed" => Failure::Reader(ReaderCode::ReadOnceConsumed),
        _ => Failure::Forbidden,
    }
}

async fn rfc3339(pool: &PgPool, unix_seconds: i64) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "select to_char(to_timestamp($1) at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .bind(unix_seconds)
    .fetch_one(pool)
    .await
}

/// The `X-Reader-Ticket` header, `<ticket_id>.<secret>` (D-136): the handle and the secret.
/// Anything else, a bare secret included, is `ticket_invalid`.
pub(crate) fn ticket_header(headers: &HeaderMap) -> Result<(Uuid, &str), Failure> {
    let invalid = || Failure::Reader(ReaderCode::TicketInvalid);
    let value = headers
        .get(TICKET_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(invalid)?;
    let (id, secret) = value.split_once('.').ok_or_else(invalid)?;
    let id = Uuid::parse_str(id).map_err(|_| invalid())?;
    if secret.is_empty() {
        return Err(invalid());
    }
    Ok((id, secret))
}

/// `GET /api/reader/tickets/{ticket_id}/book`: the whole book against a verified ticket.
pub(crate) async fn book_route(
    State(signed): Shared,
    Path(ticket_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let (header_id, secret) = ticket_header(&headers)?;
    if header_id != ticket_id {
        return Err(Failure::Reader(ReaderCode::TicketInvalid));
    }
    let (book, version) = ticket_target(&signed.pool, (ticket_id, user)).await?;
    let attempt = Attempt {
        signed: &signed,
        user,
        book,
        version,
        now: signed.clock.now(),
    };
    let stored = ready_package(&signed.pool, (book, version)).await?;
    redeem(&attempt, ticket_id, secret).await?;
    let Some(bytes) = read_package(&signed, stored).await else {
        let reason = Some("package");
        attempt
            .record(Outcome::CopyUnavailable, (Some(ticket_id), reason))
            .await?;
        return Err(Failure::Reader(ReaderCode::CopyUnavailable));
    };
    attempt
        .record(Outcome::Redeemed, (Some(ticket_id), None))
        .await?;
    Ok(package_response(bytes))
}

/// The book and version a ticket was issued for, when it was issued to this user.
pub(crate) async fn ticket_target(
    pool: &PgPool,
    (ticket, user): (Uuid, Uuid),
) -> Result<(Uuid, Uuid), Failure> {
    let invalid = || Failure::Reader(ReaderCode::TicketInvalid);
    let (owner, book, version) = opens::issued(pool, ticket).await?.ok_or_else(invalid)?;
    (owner == user)
        .then_some((book, version))
        .ok_or_else(invalid)
}

/// Verifies the ticket with identity and redeems it; a refusal is recorded and returned.
async fn redeem(attempt: &Attempt<'_>, ticket_id: Uuid, secret: &str) -> Result<(), Failure> {
    let check = TicketCheck {
        id: ticket_id,
        secret,
        book: attempt.book,
        version: attempt.version,
        redeem: true,
    };
    let verified = attempt
        .signed
        .identity
        .verify(check, attempt.now)
        .await
        .map_err(|_| Failure::PeerUnavailable)?;
    match verified {
        Verified::User(who) if who == attempt.user => Ok(()),
        Verified::User(_) => Err(Failure::Reader(ReaderCode::TicketInvalid)),
        Verified::Denied(why) => Err(refuse(attempt, ticket_id, why).await),
    }
}

async fn refuse(attempt: &Attempt<'_>, ticket_id: Uuid, why: TicketDenial) -> Failure {
    let (outcome, reason, code) = refusal(why);
    match attempt
        .record(outcome, (Some(ticket_id), Some(reason)))
        .await
    {
        Ok(()) => Failure::Reader(code),
        Err(failure) => failure,
    }
}

pub(crate) fn refusal(why: TicketDenial) -> (Outcome, &'static str, ReaderCode) {
    match why {
        TicketDenial::Invalid => (Outcome::Denied, "ticket_invalid", ReaderCode::TicketInvalid),
        TicketDenial::Expired => (
            Outcome::Expired,
            "ticket_expired",
            ReaderCode::TicketExpired,
        ),
        TicketDenial::ReadOnceConsumed => (
            Outcome::Denied,
            "read_once_consumed",
            ReaderCode::ReadOnceConsumed,
        ),
    }
}

/// The package path and hash of the Ready copy of `(book, version)`; anything else is
/// `copy_unavailable`.
pub(crate) async fn ready_package(
    pool: &PgPool,
    (book, version): (Uuid, Uuid),
) -> Result<(String, String), Failure> {
    let found: Option<(String, String)> = sqlx::query_as(
        "select package_path, content_hash from reading_copies
         where book_id = $1 and version_id = $2 and state = 'ready'",
    )
    .bind(book)
    .bind(version)
    .fetch_optional(pool)
    .await?;
    found.ok_or(Failure::Reader(ReaderCode::CopyUnavailable))
}

/// The package bytes, or `None` when the file is missing or no longer hashes to its record.
pub(crate) async fn read_package(
    signed: &SignedIn,
    (path, hash): (String, String),
) -> Option<Vec<u8>> {
    let packages = signed.packages.clone();
    let read = tokio::task::spawn_blocking(move || packages.read(&path)).await;
    let bytes = read.ok()?.map_err(|error| log_read(&error)).ok()??;
    (sha256_hex(&bytes) == hash).then_some(bytes).or_else(|| {
        tracing::error!("a package no longer matches its recorded hash");
        None
    })
}

fn log_read(error: &std::io::Error) {
    tracing::error!(%error, "package read failed");
}

fn package_response(bytes: Vec<u8>) -> Response {
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    response
}
