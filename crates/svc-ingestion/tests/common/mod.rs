//! The ingestion routes' test world: a stub identity on a real socket, the router with the
//! gateway's key, and request helpers. Shared by the route tests.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use platform_internal_http::Caller;
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_time::{Clock, SystemClock};
use serde_json::Value;
use sqlx::PgPool;
use svc_ingestion::identity_link::IdentityLink;
use svc_ingestion::signed_in::{SignedIn, routes};
use tower::ServiceExt;

pub type Failure = Box<dyn std::error::Error>;

pub const USER: &str = "00000000-0000-7000-8000-0000000000a1";

fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

async fn check(State(answer): State<(StatusCode, Value)>) -> axum::response::Response {
    (answer.0, axum::Json(answer.1)).into_response()
}

pub async fn stub_identity(answer: (StatusCode, Value)) -> Result<String, Failure> {
    let app = Router::new()
        .route("/internal/check", post(check))
        .with_state(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

pub fn world(pool: PgPool, base: String, source_hosts: Vec<String>) -> Result<Router, Failure> {
    let owner = KeyOwner {
        service: ServiceName::parse("gateway")?,
        id: KeyId(1),
    };
    let ring = KeyRing::default().with(owner, key()?);
    let issuer = TokenIssuer::new(ServiceName::parse("ingestion")?, KeyId(1), key()?);
    Ok(routes(SignedIn {
        pool,
        verifier: Verifier::new(ServiceName::parse("ingestion")?, ring),
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
        source_hosts,
    }))
}

fn token() -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse("gateway")?, KeyId(1), key()?);
    let callee = ServiceName::parse("ingestion")?;
    let token = issuer
        .issue(IssueRequest {
            callee: &callee,
            now: SystemClock.now(),
            lifetime: Duration::from_secs(30),
        })
        .ok_or("no token")?;
    Ok(token.as_str().to_owned())
}

pub struct Answered {
    pub status: StatusCode,
    pub json: Value,
}

impl Answered {
    pub fn code(&self) -> Option<&str> {
        self.json.pointer("/error/code").and_then(Value::as_str)
    }
}

pub async fn get(app: &Router, path: &str, signed_in: bool) -> Result<Answered, Failure> {
    let call = Call {
        method: "GET",
        path,
        signed_in,
        body: "",
        extra: &[],
    };
    send(app, call).await
}

/// A call: a method, a path, whether the gateway vouches for a user, a body and headers.
pub struct Call<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub signed_in: bool,
    pub body: &'a str,
    pub extra: &'a [(&'a str, &'a str)],
}

pub async fn send(app: &Router, call: Call<'_>) -> Result<Answered, Failure> {
    let mut request = Request::builder().method(call.method).uri(call.path);
    if call.signed_in {
        request = request
            .header(AUTHORIZATION, format!("Service {}", token()?))
            .header("x-user-id", USER);
    }
    for (name, value) in call.extra {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(call.body.to_owned()))?)
        .await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await?;
    Ok(Answered {
        status: parts.status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    })
}
