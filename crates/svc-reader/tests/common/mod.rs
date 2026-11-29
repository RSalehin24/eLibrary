//! The reader routes' test world: a stub identity on a real socket, the router with the gateway's
//! key and a package directory, and a request helper. Shared by the route tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, RETRY_AFTER};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use platform_internal_http::Caller;
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_time::{Clock, Instant, SystemClock};
use serde_json::Value;
use sqlx::PgPool;
use svc_reader::identity_link::IdentityLink;
use svc_reader::package_store::PackageStore;
use svc_reader::signed_in::{SignedIn, routes};
use tower::ServiceExt;
use uuid::Uuid;

pub type Failure = Box<dyn std::error::Error>;

pub const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";
pub const USER: &str = "00000000-0000-7000-8000-0000000000a1";
pub const V1: &str = "00000000-0000-7000-8000-0000000000c1";

/// What the stub identity answers per route (`check`, `mint`, `verify`) and what it was asked.
#[derive(Clone)]
pub struct Stub {
    answers: Arc<Mutex<HashMap<&'static str, (StatusCode, Value)>>>,
    asked: Arc<Mutex<Vec<(&'static str, Value)>>>,
}

impl Stub {
    pub fn set(&self, route: &'static str, answer: (StatusCode, Value)) {
        drop(self.answers.lock().map(|mut all| all.insert(route, answer)));
    }

    pub fn asked(&self, route: &str) -> Vec<Value> {
        let all = self
            .asked
            .lock()
            .map_or_else(|_| Vec::new(), |all| all.clone());
        all.into_iter()
            .filter(|(name, _)| *name == route)
            .map(|(_, body)| body)
            .collect()
    }
}

fn answer_for(stub: &Stub, route: &'static str, body: &str) -> Response {
    if let Ok(mut asked) = stub.asked.lock() {
        asked.push((route, serde_json::from_str(body).unwrap_or(Value::Null)));
    }
    let answer = stub
        .answers
        .lock()
        .ok()
        .and_then(|all| all.get(route).cloned())
        .unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, Value::Null));
    (answer.0, axum::Json(answer.1)).into_response()
}

async fn check(State(stub): State<Stub>, body: String) -> Response {
    answer_for(&stub, "check", &body)
}

async fn mint(State(stub): State<Stub>, body: String) -> Response {
    answer_for(&stub, "mint", &body)
}

async fn verify(State(stub): State<Stub>, body: String) -> Response {
    answer_for(&stub, "verify", &body)
}

/// A stub identity whose `check` answers `answer`; the other routes answer 500 until set.
pub async fn stub_identity(answer: (StatusCode, Value)) -> Result<(String, Stub), Failure> {
    let stub = Stub {
        answers: Arc::new(Mutex::new(HashMap::new())),
        asked: Arc::new(Mutex::new(Vec::new())),
    };
    stub.set("check", answer);
    let app = Router::new()
        .route("/internal/check", post(check))
        .route("/internal/tickets", post(mint))
        .route("/internal/tickets/verify", post(verify))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((base, stub))
}

fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

static DIRS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// An empty package directory of its own.
pub fn package_dir() -> Result<(PackageStore, PathBuf), Failure> {
    let count = DIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("reader-routes-{}-{count}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok((PackageStore::open(&dir)?, dir))
}

/// The router with identity at `base`, packages in `packages`, and the gateway's key.
pub fn world(pool: PgPool, base: String, packages: PackageStore) -> Result<Router, Failure> {
    let mut ring = KeyRing::default();
    for service in ["gateway", "catalog", "notify"] {
        let owner = KeyOwner {
            service: ServiceName::parse(service)?,
            id: KeyId(1),
        };
        ring = ring.with(owner, key()?);
    }
    let issuer = TokenIssuer::new(ServiceName::parse("reader")?, KeyId(1), key()?);
    Ok(routes(SignedIn {
        pool,
        packages,
        verifier: Verifier::new(ServiceName::parse("reader")?, ring),
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
    }))
}

fn service_token(from: &str) -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse(from)?, KeyId(1), key()?);
    let reader = ServiceName::parse("reader")?;
    let token = issuer
        .issue(IssueRequest {
            callee: &reader,
            now: SystemClock.now(),
            lifetime: Duration::from_secs(30),
        })
        .ok_or("no token")?;
    Ok(token.as_str().to_owned())
}

/// Who is calling: the gateway's token, a stamped user, and extra headers.
#[derive(Clone, Copy)]
pub struct Asker<'a> {
    /// The service that signs the token.
    pub from: &'a str,
    pub token: bool,
    /// The request body.
    pub body: &'a str,
    pub user: Option<&'a str>,
    pub extra: &'a [(&'a str, &'a str)],
}

/// The usual signed-in caller: the gateway's token and the test user.
pub const SIGNED_IN: Asker<'static> = Asker {
    from: "gateway",
    token: true,
    body: "",
    user: Some(USER),
    extra: &[],
};

/// An answer of the router.
pub struct Answered {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
}

impl Answered {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }

    pub fn code(&self) -> Option<String> {
        self.json()
            .pointer("/error/code")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub fn retry_after(&self) -> Option<String> {
        self.headers
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }
}

pub async fn send(
    app: &Router,
    (method, path): (&str, &str),
    caller: Asker<'_>,
) -> Result<Answered, Failure> {
    let mut request = Request::builder().method(method).uri(path);
    if caller.token {
        request = request.header(
            AUTHORIZATION,
            format!("Service {}", service_token(caller.from)?),
        );
    }
    if let Some(user) = caller.user {
        request = request.header("x-user-id", user);
    }
    for (name, value) in caller.extra {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(caller.body.to_owned()))?)
        .await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await?.to_vec();
    Ok(Answered {
        status: parts.status,
        headers: parts.headers,
        bytes,
    })
}

/// Inserts a copy of `book` `created` seconds after the start; a Ready copy points at
/// `package` (path and hash).
pub async fn copy(
    pool: &PgPool,
    (book, version, state): (&str, &str, &str),
    (created, package): (i64, Option<(&str, &str)>),
) -> Result<(), Failure> {
    let at = Instant::from_unix_seconds(1_800_000_000 + created)
        .ok_or("bad instant")?
        .to_offset_date_time();
    let (path, hash) = package.unzip();
    sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, title, language,
             package_path, content_hash, error_code, withdrawn_at, created_at, updated_at)
         values ($1, $2, 'pather-panchali', $3, $4,
             case when $4 = 'ready' then 'পথের পাঁচালী' end, case when $4 = 'ready' then 'bn' end,
             $5, $6,
             case when $4 = 'failed' then 'parse_error' end,
             case when $4 = 'withdrawn' then $7 end, $7, $7)",
    )
    .bind(Uuid::parse_str(book)?)
    .bind(Uuid::parse_str(version)?)
    .bind("a".repeat(64))
    .bind(state)
    .bind(path)
    .bind(hash)
    .bind(at)
    .execute(pool)
    .await?;
    Ok(())
}
