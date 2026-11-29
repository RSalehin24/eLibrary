//! Catalog's calls to identity (identity contract, "Internal routes"): the per-book decision
//! (`POST /internal/check`) and the number of Kindle addresses a user has
//! (`GET /internal/users/{id}`). Signed with catalog's own service token (D-101); no retries, and
//! anything but a well-formed answer counts as identity being down, so nothing is ever allowed on
//! error.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use platform_config::{ConfigError, ConfigSource, read_own_signing_key};
use platform_internal_http::{Caller, Fault, Reply, SignedCall};
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_time::Instant;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

type BuildError = Box<dyn std::error::Error + Send + Sync>;

const IDENTITY_KEY: &str = "ELIBRARY_UPSTREAM_IDENTITY";
const TIMEOUT: Duration = Duration::from_secs(2);

/// Where identity is and how catalog signs its calls.
pub struct IdentityLink {
    pub caller: Caller,
    /// `http://host:port`, without a trailing slash.
    pub base: String,
}

/// Identity did not answer in time, or answered something that is not the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerDown;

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

#[derive(Serialize)]
struct GlobalCheck<'a> {
    user_id: Uuid,
    scope: &'a str,
}

#[derive(Deserialize)]
struct CheckAnswer {
    decision: String,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct UserAnswer {
    kindle_addresses: Vec<String>,
}

impl IdentityLink {
    /// The link from `ELIBRARY_UPSTREAM_IDENTITY` and catalog's own key
    /// (`ELIBRARY_SERVICE_TOKEN_KEY_FILE`).
    ///
    /// # Errors
    /// A missing or malformed setting, or an unreadable or short key.
    pub fn from_config(source: &impl ConfigSource) -> Result<Self, BuildError> {
        let base = source
            .get(IDENTITY_KEY)
            .filter(|base| base.starts_with("http://"))
            .ok_or_else(|| ConfigError::InvalidValue {
                key: IDENTITY_KEY.to_owned(),
            })?;
        let (key_id, secret) =
            read_own_signing_key(source)?.ok_or_else(|| ConfigError::Missing {
                key: "ELIBRARY_SERVICE_TOKEN_KEY_FILE".to_owned(),
            })?;
        let issuer = TokenIssuer::new(
            ServiceName::parse("catalog")?,
            KeyId(key_id),
            SigningKey::from_hex(secret.expose())?,
        );
        Ok(Self {
            caller: Caller::new(issuer),
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// The decision on `scope` for `user` and a book catalog shows as published and not deleted.
    pub(crate) async fn check(
        &self,
        (user, scope, book): (Uuid, &str, Uuid),
        now: Instant,
    ) -> Result<Decision, PeerDown> {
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
        let reply = self
            .send((Method::POST, &url, SignedCall::json_body(&body)), now)
            .await?;
        let answer: CheckAnswer = parse(&reply, StatusCode::OK)?;
        match (answer.decision.as_str(), answer.reason) {
            ("allow", None) => Ok(Decision::Allow),
            ("deny", Some(reason)) => Ok(Decision::Deny(reason)),
            _ => Err(PeerDown),
        }
    }

    /// The decision on a global scope (no book), such as `manage_catalog`.
    pub(crate) async fn check_scope(
        &self,
        (user, scope): (Uuid, &str),
        now: Instant,
    ) -> Result<Decision, PeerDown> {
        let body = GlobalCheck {
            user_id: user,
            scope,
        };
        let url = format!("{}/internal/check", self.base);
        let reply = self
            .send((Method::POST, &url, SignedCall::json_body(&body)), now)
            .await?;
        let answer: CheckAnswer = parse(&reply, StatusCode::OK)?;
        match (answer.decision.as_str(), answer.reason) {
            ("allow", None) => Ok(Decision::Allow),
            ("deny", Some(reason)) => Ok(Decision::Deny(reason)),
            _ => Err(PeerDown),
        }
    }

    /// How many Kindle addresses `user` has; `None` for a user identity does not know.
    pub(crate) async fn kindle_addresses(
        &self,
        user: Uuid,
        now: Instant,
    ) -> Result<Option<usize>, PeerDown> {
        let url = format!("{}/internal/users/{user}", self.base);
        let reply = self.send((Method::GET, &url, None), now).await?;
        address_count(&reply)
    }

    async fn send(
        &self,
        (method, url, body): (Method, &str, Option<Vec<u8>>),
        now: Instant,
    ) -> Result<Reply, PeerDown> {
        let call = SignedCall {
            method,
            url,
            callee: "identity",
            timeout: TIMEOUT,
            now,
            body,
        };
        self.caller.call(call).await.map_err(down)
    }
}

fn down(fault: Fault) -> PeerDown {
    tracing::warn!(?fault, "identity call failed");
    PeerDown
}

/// `None` for an unknown user (404), else the length of the address list.
fn address_count(reply: &Reply) -> Result<Option<usize>, PeerDown> {
    if reply.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let answer: UserAnswer = parse(reply, StatusCode::OK)?;
    Ok(Some(answer.kindle_addresses.len()))
}

fn parse<T: for<'de> Deserialize<'de>>(reply: &Reply, expected: StatusCode) -> Result<T, PeerDown> {
    if reply.status != expected {
        tracing::warn!(status = %reply.status, "identity answered unexpectedly");
        return Err(PeerDown);
    }
    serde_json::from_slice(&reply.body).map_err(|_| PeerDown)
}
