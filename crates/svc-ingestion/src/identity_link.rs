//! Ingestion's call to identity (identity contract, "Internal routes"): the decision on a global
//! scope (`POST /internal/check`, no book). Signed with ingestion's own service token (D-101);
//! no retries, and anything but a well-formed answer counts as identity being down, so nothing
//! is ever allowed on error.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use platform_internal_http::{Caller, Fault, Reply, SignedCall};
use platform_time::Instant;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(2);

/// Where identity is and how ingestion signs its calls.
pub struct IdentityLink {
    pub caller: Caller,
    /// `http://host:port`, without a trailing slash.
    pub base: String,
}

/// Identity did not answer in time, or answered something that is not the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerDown;

/// Identity's decision for one subject and scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Deny(String),
}

#[derive(Serialize)]
struct CheckBody<'a> {
    user_id: Uuid,
    scope: &'a str,
}

#[derive(Deserialize)]
struct CheckAnswer {
    decision: String,
    reason: Option<String>,
}

impl IdentityLink {
    /// The decision on the global `scope` for `user`.
    pub(crate) async fn check(
        &self,
        (user, scope): (Uuid, &str),
        now: Instant,
    ) -> Result<Decision, PeerDown> {
        let body = CheckBody {
            user_id: user,
            scope,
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
        let reply = self.caller.call(call).await.map_err(down)?;
        decision_of(&reply)
    }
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

fn down(fault: Fault) -> PeerDown {
    tracing::warn!(?fault, "identity call failed");
    PeerDown
}
