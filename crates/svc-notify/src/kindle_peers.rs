//! Notify's calls for a Kindle delivery: catalog's book facts and EPUB stream, identity's
//! decision and user record, and the status report back to catalog. All signed with notify's
//! service token (D-101), all with timeouts, none retried here. A failed or malformed answer is
//! [`Down`]: the delivery goes back to the retry schedule and nothing is ever allowed on error.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use platform_internal_http::{Caller, Fault, Reply, SignedCall};
use platform_time::Instant;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const SHORT: Duration = Duration::from_secs(5);
const STREAM: Duration = Duration::from_secs(60);

/// The usual answer is a small JSON document.
const ANSWER_LIMIT: usize = 1024 * 1024;

/// The EPUB stream is bounded: catalog caps files at 50 MiB, and a longer body is a fault.
const STREAM_LIMIT: usize = 64 * 1024 * 1024;

/// Where the peers are and how notify signs its calls.
#[derive(Clone, Copy)]
pub struct Peers<'a> {
    pub caller: &'a Caller,
    pub identity: &'a str,
    pub catalog: &'a str,
}

/// A peer did not answer in time or answered something that is not the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Down;

/// What catalog says about one book.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BookFacts {
    pub slug: String,
    pub state: String,
    pub deleted: bool,
}

/// Identity's decision on the `kindle` scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny(String),
}

/// What identity holds about the user that a delivery needs.
#[derive(Clone, Deserialize)]
pub struct UserFacts {
    pub language: String,
    pub kindle_addresses: Vec<String>,
}

impl std::fmt::Debug for UserFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserFacts")
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

/// The body of the status report to catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub status: &'static str,
    pub error_class: Option<&'static str>,
    pub reason: Option<&'static str>,
}

/// How catalog took a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ack {
    /// Stored (or already stored): done.
    Stored,
    /// Catalog does not know the request or holds the other final status: retrying cannot help.
    Refused,
}

#[derive(Serialize)]
struct BookState {
    published: bool,
    deleted: bool,
}

#[derive(Serialize)]
struct CheckBody {
    user_id: Uuid,
    scope: &'static str,
    book_id: Uuid,
    book_state: BookState,
}

#[derive(Deserialize)]
struct CheckAnswer {
    decision: String,
    reason: Option<String>,
}

/// One signed call: method, URL, optional JSON body and how long and how much it may take.
struct Request<'a> {
    method: Method,
    url: String,
    callee: &'a str,
    body: Option<Vec<u8>>,
    timeout: Duration,
    limit: usize,
}

impl<'a> Request<'a> {
    fn new(method: Method, callee: &'a str, url: String) -> Self {
        Self {
            method,
            url,
            callee,
            body: None,
            timeout: SHORT,
            limit: ANSWER_LIMIT,
        }
    }

    fn json<B: Serialize>(self, body: &B) -> Self {
        Self {
            body: SignedCall::json_body(body),
            ..self
        }
    }

    /// For a file: a longer wait and the stream limit.
    fn streaming(self) -> Self {
        Self {
            timeout: STREAM,
            limit: STREAM_LIMIT,
            ..self
        }
    }
}

impl Peers<'_> {
    /// Catalog's facts for `book`; `None` when catalog does not know it.
    ///
    /// # Errors
    /// [`Down`] for anything but a well-formed 200 or 404.
    pub async fn book(&self, book: Uuid, now: Instant) -> Result<Option<BookFacts>, Down> {
        let url = format!("{}/internal/books/{book}", self.catalog);
        let reply = self
            .send(Request::new(Method::GET, "catalog", url), now)
            .await?;
        found(&reply)
    }

    /// Identity's decision on `kindle` for `user` and a book in the state catalog reported.
    ///
    /// # Errors
    /// [`Down`] for anything but a well-formed answer.
    pub async fn verdict(
        &self,
        (user, book): (Uuid, Uuid),
        (facts, now): (&BookFacts, Instant),
    ) -> Result<Verdict, Down> {
        let body = CheckBody {
            user_id: user,
            scope: "kindle",
            book_id: book,
            book_state: BookState {
                published: facts.state == "published",
                deleted: facts.deleted,
            },
        };
        let url = format!("{}/internal/check", self.identity);
        let call = Request::new(Method::POST, "identity", url).json(&body);
        verdict_of(&self.send(call, now).await?)
    }

    /// Identity's record of `user`; `None` for an unknown user.
    ///
    /// # Errors
    /// [`Down`] for anything but a well-formed 200 or 404.
    pub async fn user(&self, user: Uuid, now: Instant) -> Result<Option<UserFacts>, Down> {
        let url = format!("{}/internal/users/{user}", self.identity);
        let reply = self
            .send(Request::new(Method::GET, "identity", url), now)
            .await?;
        found(&reply)
    }

    /// The whole EPUB of a published version; `None` when catalog has no such published file.
    ///
    /// # Errors
    /// [`Down`] for anything but a 200 with a body or a 404.
    pub async fn epub(
        &self,
        (book, version): (Uuid, Uuid),
        now: Instant,
    ) -> Result<Option<Vec<u8>>, Down> {
        let url = format!(
            "{}/internal/books/{book}/versions/{version}/epub",
            self.catalog
        );
        let call = Request::new(Method::GET, "catalog", url).streaming();
        let reply = self.send(call, now).await?;
        match reply.status {
            StatusCode::OK => Ok(Some(reply.body)),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Down),
        }
    }

    /// Tells catalog the final status of request `id`.
    ///
    /// # Errors
    /// [`Down`] when catalog did not take the report and it is worth sending again.
    pub async fn report(&self, (id, report): (Uuid, &Report), now: Instant) -> Result<Ack, Down> {
        let url = format!("{}/internal/kindle-requests/{id}/status", self.catalog);
        let call = Request::new(Method::POST, "catalog", url).json(report);
        let reply = self.send(call, now).await?;
        ack_of(reply.status)
    }

    async fn send(&self, request: Request<'_>, now: Instant) -> Result<Reply, Down> {
        let callee = request.callee;
        let call = SignedCall {
            method: request.method,
            url: &request.url,
            callee,
            timeout: request.timeout,
            now,
            body: request.body,
        };
        let answer = self.caller.call_with_limit(call, request.limit).await;
        answer.map_err(|fault| unreachable_peer(fault, callee))
    }
}

fn unreachable_peer(fault: Fault, callee: &str) -> Down {
    tracing::warn!(?fault, callee, "call failed");
    Down
}

/// Catalog stored the report, or will never take it (unknown request, other final status,
/// refused body): sending it again cannot help.
fn ack_of(status: StatusCode) -> Result<Ack, Down> {
    match status {
        StatusCode::OK => Ok(Ack::Stored),
        StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
            Ok(Ack::Refused)
        }
        _ => Err(Down),
    }
}

/// `None` for a 404, the parsed body for a 200, [`Down`] for the rest.
fn found<T: for<'de> Deserialize<'de>>(reply: &Reply) -> Result<Option<T>, Down> {
    match reply.status {
        StatusCode::NOT_FOUND => Ok(None),
        StatusCode::OK => serde_json::from_slice(&reply.body)
            .map(Some)
            .map_err(|_| Down),
        _ => Err(Down),
    }
}

fn verdict_of(reply: &Reply) -> Result<Verdict, Down> {
    if reply.status != StatusCode::OK {
        return Err(Down);
    }
    let answer: CheckAnswer = serde_json::from_slice(&reply.body).map_err(|_| Down)?;
    match (answer.decision.as_str(), answer.reason) {
        ("allow", None) => Ok(Verdict::Allow),
        ("deny", Some(reason)) => Ok(Verdict::Deny(reason)),
        _ => Err(Down),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: &str) -> Reply {
        Reply {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::IM_A_TEAPOT),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn a_decision_needs_the_exact_contract_shape() {
        assert_eq!(
            verdict_of(&reply(200, r#"{"decision":"allow"}"#)),
            Ok(Verdict::Allow)
        );
        assert_eq!(
            verdict_of(&reply(200, r#"{"decision":"deny","reason":"no_scope"}"#)),
            Ok(Verdict::Deny("no_scope".to_owned()))
        );
        let bad = [
            reply(200, r#"{"decision":"deny"}"#),
            reply(200, r#"{"decision":"allow","reason":"x"}"#),
            reply(200, r#"{"decision":"maybe"}"#),
            reply(200, "nonsense"),
            reply(500, r#"{"decision":"allow"}"#),
            reply(401, ""),
        ];
        assert!(bad.iter().all(|answer| verdict_of(answer) == Err(Down)));
    }

    #[test]
    fn a_report_is_stored_refused_or_worth_repeating() {
        assert_eq!(ack_of(StatusCode::OK), Ok(Ack::Stored));
        assert_eq!(ack_of(StatusCode::NOT_FOUND), Ok(Ack::Refused));
        assert_eq!(ack_of(StatusCode::CONFLICT), Ok(Ack::Refused));
        assert_eq!(ack_of(StatusCode::SERVICE_UNAVAILABLE), Err(Down));
        assert_eq!(ack_of(StatusCode::UNAUTHORIZED), Err(Down));
    }

    #[test]
    fn a_404_is_unknown_and_other_failures_are_down() {
        assert_eq!(found::<BookFacts>(&reply(404, "")), Ok(None));
        assert_eq!(found::<BookFacts>(&reply(503, "")), Err(Down));
        assert_eq!(found::<BookFacts>(&reply(200, "{}")), Err(Down));
        let ok = found::<BookFacts>(&reply(
            200,
            r#"{"id":"x","slug":"a","title":null,"state":"published","current_version_id":null,"deleted":false}"#,
        ));
        assert_eq!(
            ok.map(|facts| facts.map(|f| f.slug)),
            Ok(Some("a".to_owned()))
        );
    }

    #[test]
    fn user_facts_debug_hides_addresses() {
        let facts = UserFacts {
            language: "bn".to_owned(),
            kindle_addresses: vec!["me@kindle.com".to_owned()],
        };
        assert!(!format!("{facts:?}").contains("kindle.com"));
    }
}
