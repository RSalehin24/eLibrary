//! The reader's calls to identity (identity contract, "Internal routes"), signed with the
//! reader's own service token (D-101). No retries, and anything but a well-formed answer counts
//! as identity being down, so nothing is ever allowed on error.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use platform_internal_http::{Caller, Fault, Reply, SignedCall};
use platform_time::Instant;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(2);

/// Where identity is and how the reader signs its calls.
pub struct IdentityLink {
    pub caller: Caller,
    /// `http://host:port`, without a trailing slash.
    pub base: String,
}

/// Identity did not answer in time, or answered something that is not the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerDown;

/// A minted reading ticket; the clear ticket is shown to the user once and never stored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Minted {
    pub ticket: String,
    pub ticket_id: Uuid,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Why identity refused to mint a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MintError {
    /// The deny reason of the decision (`read_once_consumed`, `no_scope`, `book_not_published`).
    Denied(String),
    Down(PeerDown),
}

/// Why identity refused a ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TicketDenial {
    Invalid,
    Expired,
    ReadOnceConsumed,
}

/// The result of verifying a ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verified {
    User(Uuid),
    Denied(TicketDenial),
}

/// Identity's decision for one subject, scope and book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Deny(String),
}

#[derive(Serialize)]
struct BookState {
    published: bool,
    deleted: bool,
}

#[derive(Serialize)]
struct CheckBody<'a> {
    user_id: Uuid,
    scope: &'a str,
    book_id: Uuid,
    book_state: BookState,
}

#[derive(Deserialize)]
struct CheckAnswer {
    decision: String,
    reason: Option<String>,
}

impl IdentityLink {
    /// The decision on `scope` for `user` and a book the reader holds a live copy of.
    pub(crate) async fn check(
        &self,
        question: (Uuid, &str, Uuid),
        now: Instant,
    ) -> Result<Decision, PeerDown> {
        let reply = self.send_check(question, now).await?;
        decision_of(&reply)
    }

    async fn send_check(
        &self,
        (user, scope, book): (Uuid, &str, Uuid),
        now: Instant,
    ) -> Result<Reply, PeerDown> {
        let body = CheckBody {
            user_id: user,
            scope,
            book_id: book,
            book_state: BookState {
                published: true,
                deleted: false,
            },
        };
        let url = format!("{}/internal/check", self.base);
        let call = SignedCall {
            method: Method::POST,
            url: &url,
            callee: "identity",
            timeout: TIMEOUT,
            now,
            body: SignedCall::json_body(&body),
        };
        self.caller.call(call).await.map_err(down)
    }
}

#[derive(Serialize)]
struct MintBody {
    #[serde(rename = "user_id")]
    user: Uuid,
    #[serde(rename = "book_id")]
    book: Uuid,
    #[serde(rename = "version_id")]
    version: Uuid,
}

/// What identity is asked to verify.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct TicketCheck<'a> {
    #[serde(rename = "ticket_id")]
    pub id: Uuid,
    #[serde(rename = "ticket")]
    pub secret: &'a str,
    #[serde(rename = "book_id")]
    pub book: Uuid,
    #[serde(rename = "version_id")]
    pub version: Uuid,
    /// Consume read-once (idempotent for the same ticket).
    pub redeem: bool,
}

#[derive(Deserialize)]
struct Detail {
    reason: Option<String>,
}

#[derive(Deserialize)]
struct ErrorBodyIn {
    code: String,
    details: Option<Detail>,
}

#[derive(Deserialize)]
struct ErrorIn {
    error: ErrorBodyIn,
}

#[derive(Deserialize)]
struct UserIn {
    user_id: Uuid,
}

impl IdentityLink {
    /// Asks identity to decide and mint a reading ticket for `user` on `(book, version)`.
    pub(crate) async fn mint(
        &self,
        (user, book, version): (Uuid, Uuid, Uuid),
        now: Instant,
    ) -> Result<Minted, MintError> {
        let body = MintBody {
            user,
            book,
            version,
        };
        let reply = self
            .send(("/internal/tickets", &body), now)
            .await
            .map_err(MintError::Down)?;
        minted_of(&reply)
    }

    /// Verifies a ticket with identity; `check.redeem` consumes read-once.
    pub(crate) async fn verify(
        &self,
        check: TicketCheck<'_>,
        now: Instant,
    ) -> Result<Verified, PeerDown> {
        let reply = self.send(("/internal/tickets/verify", &check), now).await?;
        verified_of(&reply)
    }

    async fn send<B: Serialize>(
        &self,
        (path, body): (&str, &B),
        now: Instant,
    ) -> Result<Reply, PeerDown> {
        let url = format!("{}{path}", self.base);
        let call = SignedCall {
            method: Method::POST,
            url: &url,
            callee: "identity",
            timeout: TIMEOUT,
            now,
            body: SignedCall::json_body(body),
        };
        self.caller.call(call).await.map_err(down)
    }
}

fn minted_of(reply: &Reply) -> Result<Minted, MintError> {
    match reply.status {
        StatusCode::OK => {
            serde_json::from_slice(&reply.body).map_err(|_| MintError::Down(PeerDown))
        }
        StatusCode::FORBIDDEN => Err(refusal(reply)),
        _ => Err(MintError::Down(PeerDown)),
    }
}

fn verified_of(reply: &Reply) -> Result<Verified, PeerDown> {
    if reply.status == StatusCode::OK {
        let user: UserIn = serde_json::from_slice(&reply.body).map_err(|_| PeerDown)?;
        return Ok(Verified::User(user.user_id));
    }
    denial_of(reply).map(Verified::Denied).ok_or(PeerDown)
}

/// The reason in a `forbidden` answer, or "identity is down" when the body is not the contract.
fn refusal(reply: &Reply) -> MintError {
    let parsed: Result<ErrorIn, _> = serde_json::from_slice(&reply.body);
    match parsed {
        Ok(error) if error.error.code == "forbidden" => MintError::Denied(
            error
                .error
                .details
                .and_then(|detail| detail.reason)
                .unwrap_or_default(),
        ),
        Ok(_) | Err(_) => MintError::Down(PeerDown),
    }
}

/// The ticket denial a 403 or 410 answer names; `None` for anything else.
fn denial_of(reply: &Reply) -> Option<TicketDenial> {
    let parsed: ErrorIn = serde_json::from_slice(&reply.body).ok()?;
    match (reply.status.as_u16(), parsed.error.code.as_str()) {
        (403, "ticket_invalid") => Some(TicketDenial::Invalid),
        (410, "ticket_expired") => Some(TicketDenial::Expired),
        (403, "read_once_consumed") => Some(TicketDenial::ReadOnceConsumed),
        _ => None,
    }
}

fn down(fault: Fault) -> PeerDown {
    tracing::warn!(?fault, "identity call failed");
    PeerDown
}

fn decision_of(reply: &Reply) -> Result<Decision, PeerDown> {
    if reply.status != StatusCode::OK {
        tracing::warn!(status = %reply.status, "identity answered unexpectedly");
        return Err(PeerDown);
    }
    let answer: CheckAnswer = serde_json::from_slice(&reply.body).map_err(|_| PeerDown)?;
    match (answer.decision.as_str(), answer.reason) {
        ("allow", None) => Ok(Decision::Allow),
        ("deny", Some(reason)) => Ok(Decision::Deny(reason)),
        _ => Err(PeerDown),
    }
}
