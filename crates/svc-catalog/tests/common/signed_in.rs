//! The stub identity on a real socket and the catalog world with the signed-in routes, shared by
//! the tests of the Kindle send and of the Files tab and EPUB download. Included by those tests
//! only (`#[path]`), so the other test binaries do not carry it unused.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, TokenIssuer};
use platform_time::SystemClock;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_catalog::IdentityLink;
use svc_catalog::http::{self, SignedIn};

use crate::common::{self, BOOK, Failure, Parts, parts, publish, staged_build};

/// What the stub identity answers and what it was asked.
#[derive(Clone)]
pub struct Stub {
    answer: Arc<Mutex<Answer>>,
    checks: Arc<Mutex<Vec<Value>>>,
}

#[derive(Clone)]
struct Answer {
    decision: Value,
    /// `None`: identity does not know the user.
    addresses: Option<usize>,
}

impl Stub {
    pub fn set(&self, decision: Value, addresses: Option<usize>) {
        let new = Answer {
            decision,
            addresses,
        };
        drop(self.answer.lock().map(|mut answer| *answer = new));
    }

    fn answer(&self) -> Option<Answer> {
        self.answer.lock().ok().map(|answer| answer.clone())
    }

    pub fn checks(&self) -> Vec<Value> {
        self.checks
            .lock()
            .map_or_else(|_| Vec::new(), |seen| seen.clone())
    }
}

fn signed(headers: &HeaderMap) -> bool {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Service "))
}

async fn check(State(stub): State<Stub>, headers: HeaderMap, body: String) -> Response {
    let asked: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if let Ok(mut seen) = stub.checks.lock() {
        seen.push(asked);
    }
    match stub.answer() {
        Some(answer) if signed(&headers) => axum::Json(answer.decision).into_response(),
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn user(State(stub): State<Stub>) -> Response {
    let addresses = stub.answer().and_then(|answer| answer.addresses);
    addresses.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |count| {
            let list: Vec<String> = (0..count).map(|n| format!("r{n}@kindle.com")).collect();
            let body = json!({"status": "active", "language": "bn", "kindle_addresses": list});
            axum::Json(body).into_response()
        },
    )
}

pub async fn stub_identity() -> Result<(String, Stub), Failure> {
    let stub = Stub {
        answer: Arc::new(Mutex::new(Answer {
            decision: json!({"decision": "allow"}),
            addresses: Some(2),
        })),
        checks: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/internal/check", post(check))
        .route("/internal/users/{id}", get(user))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((base, stub))
}

/// The catalog routes with the signed-in ones, the database and the blob directory.
pub struct World {
    pub app: Router,
    pub pool: PgPool,
    pub dir: std::path::PathBuf,
}

impl World {
    pub fn clean(self) -> Result<(), Failure> {
        Ok(std::fs::remove_dir_all(&self.dir)?)
    }
}

/// The world with identity at `base` and one published book.
pub async fn world_at(base: String) -> Result<World, Failure> {
    let Parts { app, stores, dir } = parts().await?;
    let issuer = TokenIssuer::new(ServiceName::parse("catalog")?, KeyId(1), common::key()?);
    let signed = SignedIn {
        pool: stores.pool.clone(),
        blobs: stores.blobs.clone(),
        verifier: common::verifier()?,
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
    };
    let app = app.merge(http::signed_in_routes_with(signed));
    let build = staged_build(&app, BOOK, "build-1").await?;
    assert_eq!(publish(&app, BOOK, &build).await?.0, StatusCode::CREATED);
    Ok(World {
        app,
        pool: stores.pool,
        dir,
    })
}
