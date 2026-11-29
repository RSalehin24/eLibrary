//! Helpers shared by the database tests: the router over a throwaway Postgres and blob store,
//! service tokens, and a minimal build that passes intake.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_testkit::TestDatabase;
use platform_time::{Clock, SystemClock};
use serde_json::{Value, json};
use svc_catalog::http::{self, Internal};
use svc_catalog::jobs::Stores;
use svc_catalog::{BlobId, BlobStore, MIGRATIONS};
use tower::ServiceExt;
use uuid::Uuid;

pub type Failure = Box<dyn std::error::Error>;

pub const BOOK: &str = "00000000-0000-7000-8000-00000000b001";
pub const OTHER_BOOK: &str = "00000000-0000-7000-8000-00000000b002";

pub fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

/// Every caller is known to catalog; each route serves only some of them.
pub fn verifier() -> Result<Verifier, Failure> {
    let mut ring = KeyRing::default();
    for service in ["ingestion", "reader", "notify", "identity", "gateway"] {
        let owner = KeyOwner {
            service: ServiceName::parse(service)?,
            id: KeyId(1),
        };
        ring = ring.with(owner, key()?);
    }
    Ok(Verifier::new(ServiceName::parse("catalog")?, ring))
}

/// The router, the stores behind it and the blob store's directory.
pub struct Parts {
    pub app: Router,
    pub stores: Stores,
    pub dir: std::path::PathBuf,
}

pub async fn parts() -> Result<Parts, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let dir = std::env::temp_dir().join(format!("catalog-publish-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;
    let blobs = BlobStore::open(&dir)?;
    let internal = Internal {
        pool: pool.clone(),
        blobs: blobs.clone(),
        verifier: verifier()?,
        clock: Box::new(SystemClock),
    };
    let app =
        http::routes_with(pool.clone(), blobs.clone()).merge(http::internal_routes_with(internal));
    let stores = Stores { pool, blobs };
    Ok(Parts { app, stores, dir })
}

pub fn token_for(caller: &str) -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse(caller)?, KeyId(1), key()?);
    let request = IssueRequest {
        callee: &ServiceName::parse("catalog")?,
        now: SystemClock.now(),
        lifetime: Duration::from_secs(30),
    };
    Ok(issuer.issue(request).ok_or("no token")?.as_str().to_owned())
}

pub fn sha(bytes: &[u8]) -> String {
    BlobId::of(bytes).as_str().to_owned()
}

/// Sends a request as `caller` (`None`: no token) and returns the status and the JSON body.
pub async fn send(
    app: &Router,
    caller: Option<&str>,
    (method, path, body): (&str, &str, Vec<u8>),
) -> Result<(StatusCode, Value), Failure> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(caller) = caller {
        builder = builder.header(AUTHORIZATION, format!("Service {}", token_for(caller)?));
    }
    let response = app.clone().oneshot(builder.body(Body::from(body))?).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

pub async fn stage(app: &Router, book: &str, bytes: &[u8]) -> Result<StatusCode, Failure> {
    let path = format!("/internal/books/{book}/staged/{}", sha(bytes));
    Ok(send(app, Some("ingestion"), ("PUT", &path, bytes.to_vec()))
        .await?
        .0)
}

pub async fn publish(
    app: &Router,
    book: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Failure> {
    let path = format!("/internal/books/{book}/versions");
    send(
        app,
        Some("ingestion"),
        ("POST", &path, serde_json::to_vec(body)?),
    )
    .await
}

/// One stored ZIP entry: local header plus data, and its central directory record.
pub fn stored_entry(name: &str, data: &[u8], offset: usize) -> Result<(Vec<u8>, Vec<u8>), Failure> {
    let (name_len, size) = (u16::try_from(name.len())?, u32::try_from(data.len())?);
    let mut local = 0x0403_4b50_u32.to_le_bytes().to_vec();
    local.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    local.extend_from_slice(&size.to_le_bytes());
    local.extend_from_slice(&size.to_le_bytes());
    local.extend_from_slice(&name_len.to_le_bytes());
    local.extend_from_slice(&[0, 0]);
    local.extend_from_slice(name.as_bytes());
    local.extend_from_slice(data);
    let mut central = 0x0201_4b50_u32.to_le_bytes().to_vec();
    central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&name_len.to_le_bytes());
    central.extend_from_slice(&[0; 12]);
    central.extend_from_slice(&u32::try_from(offset)?.to_le_bytes());
    central.extend_from_slice(name.as_bytes());
    Ok((local, central))
}

/// A minimal EPUB container that passes intake; `tag` makes each build's bytes distinct.
pub fn epub(tag: &str) -> Result<Vec<u8>, Failure> {
    let parts = [
        ("mimetype", b"application/epub+zip".to_vec()),
        (
            "META-INF/container.xml",
            format!("<container id='{tag}'/>").into_bytes(),
        ),
    ];
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let (local, central) = stored_entry(name, data, out.len())?;
        out.extend(local);
        directory.extend(central);
    }
    let at = u32::try_from(out.len())?;
    let directory_len = u32::try_from(directory.len())?;
    out.extend(directory);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
    out.extend_from_slice(&directory_len.to_le_bytes());
    out.extend_from_slice(&at.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// A PNG header of 600 by 900 pixels; intake reads headers only.
pub fn cover() -> Vec<u8> {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&600_u32.to_be_bytes());
    png.extend_from_slice(&900_u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    png
}

pub const PREVIEW: &[u8] = b"<p>First page</p><script>alert(1)</script>";

/// The artifacts of one build, staged, and the publish body naming them.
pub async fn staged_build(app: &Router, book: &str, tag: &str) -> Result<Value, Failure> {
    let (book_bytes, cover_bytes) = (epub(tag)?, cover());
    for bytes in [book_bytes.as_slice(), cover_bytes.as_slice(), PREVIEW] {
        assert_eq!(stage(app, book, bytes).await?, StatusCode::NO_CONTENT);
    }
    Ok(json!({
        "build_hash": sha(tag.as_bytes()), "source_hash": sha(b"source"),
        "builder_version": "builder-1", "ingestion_request_id": "req-1",
        "slug": "pather-panchali", "title": "পথের পাঁচালী", "language": "bn",
        "summary": "A village childhood.", "preview_chars": 120,
        "credits": [{"role": "writer", "name": "বিভূতিভূষণ বন্দ্যোপাধ্যায়"}],
        "epub_sha256": sha(&book_bytes), "cover_sha256": sha(&cover_bytes),
        "preview_sha256": sha(PREVIEW),
    }))
}

/// The text at a JSON pointer; missing and `null` read as `None`.
pub fn at<'a>(body: &'a Value, pointer: &str) -> Option<&'a str> {
    body.pointer(pointer).and_then(Value::as_str)
}

pub fn number(body: &Value, pointer: &str) -> Option<i64> {
    body.pointer(pointer).and_then(Value::as_i64)
}
