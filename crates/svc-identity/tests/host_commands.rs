//! `seed-first-admin` against a real Postgres: ignored in a plain `cargo test`; run by
//! `cargo xtask check` (gate Q4).

use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{Request, StatusCode};
use domain_credentials::Email;
use domain_text::DisplayText;
use platform_config::{MapSource, PublicOrigin};
use platform_service_token::{KeyRing, ServiceName, Verifier};
use platform_testkit::TestDatabase;
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;
use svc_identity::host_commands::{SeedArgs, SeedOutcome, SeedRequest, seed_first_admin};
use svc_identity::vault::VaultKey;
use svc_identity::{MIGRATIONS, http};
use tower::ServiceExt;

type Failure = Box<dyn std::error::Error>;

fn request(address: &str) -> Result<SeedRequest, Failure> {
    Ok(SeedRequest {
        email: Email::parse(address)?,
        display_name: DisplayText::new("Owner"),
        language: "bn",
    })
}

async fn pool() -> Result<PgPool, Failure> {
    Ok(TestDatabase::create(&MIGRATIONS).await?.pool)
}

fn created(outcome: SeedOutcome) -> Result<(uuid::Uuid, String), Failure> {
    match outcome {
        SeedOutcome::Created { user, token } => Ok((user, token)),
        other @ (SeedOutcome::Planned | SeedOutcome::AdminExists | SeedOutcome::EmailTaken) => {
            Err(format!("expected Created, got {other:?}").into())
        }
    }
}

fn accept(body: &str) -> Result<Request<Body>, Failure> {
    Ok(Request::post("/api/identity/invites/accept")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))?)
}

async fn count(pool: &PgPool, table: &str) -> Result<i64, Failure> {
    let sql = format!("select count(*) from {table}");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await?)
}

async fn seed(pool: &PgPool, address: &str, apply: bool) -> Result<SeedOutcome, Failure> {
    let args = SeedArgs {
        request: request(address)?,
        apply,
    };
    Ok(seed_first_admin(pool, SystemClock.now(), &args).await?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_dry_run_writes_nothing() -> Result<(), Failure> {
    let pool = pool().await?;
    assert_eq!(
        seed(&pool, "owner@example.org", false).await?,
        SeedOutcome::Planned
    );
    assert_empty(
        &pool,
        &["users", "links", "audit_log", "events", "email_requests"],
    )
    .await
}

async fn assert_empty(pool: &PgPool, tables: &[&str]) -> Result<(), Failure> {
    for table in tables {
        assert_eq!(count(pool, table).await?, 0, "{table}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn apply_creates_an_invited_admin_with_a_link_but_no_password_mail_or_event()
-> Result<(), Failure> {
    let pool = pool().await?;
    let outcome = seed(&pool, "Owner@Example.org", true).await?;
    let (user, token) = created(outcome)?;
    let row: (String, String, String, bool) =
        sqlx::query_as("select email, status, role, totp_required from users where id = $1")
            .bind(user)
            .fetch_one(&pool)
            .await?;
    let expected = ("owner@example.org", "invited", "admin", true);
    assert_eq!(
        (row.0.as_str(), row.1.as_str(), row.2.as_str(), row.3),
        expected
    );
    assert_eq!(count(&pool, "credentials").await?, 0);
    assert_eq!(count(&pool, "email_requests").await?, 0);
    assert_eq!(count(&pool, "events").await?, 0);
    assert_audited(&pool).await?;
    let stored: i64 = sqlx::query_scalar(
        "select count(*) from links where state = 'issued' and purpose = 'invite'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(stored, 1);
    assert_no_token_stored(&pool, &token).await?;
    Ok(())
}

async fn assert_audited(pool: &PgPool) -> Result<(), Failure> {
    let audit: (String, String) = sqlx::query_as("select actor, action from audit_log")
        .fetch_one(pool)
        .await?;
    assert_eq!(
        audit,
        ("host:seed-first-admin".into(), "first_admin_seeded".into())
    );
    Ok(())
}

/// Only the hash is stored; the token itself is nowhere in the database.
async fn assert_no_token_stored(pool: &PgPool, token: &str) -> Result<(), Failure> {
    let leaked: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where subject is null or detail::text like '%' || $1 || '%'",
    )
    .bind(token)
    .fetch_one(pool)
    .await?;
    assert_eq!(leaked, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn it_refuses_when_an_admin_exists_in_any_state_and_when_the_address_is_taken()
-> Result<(), Failure> {
    let pool = pool().await?;
    assert!(matches!(
        seed(&pool, "owner@example.org", true).await?,
        SeedOutcome::Created { .. }
    ));
    assert_eq!(
        seed(&pool, "other@example.org", true).await?,
        SeedOutcome::AdminExists
    );
    assert_eq!(
        seed(&pool, "other@example.org", false).await?,
        SeedOutcome::AdminExists
    );
    assert_eq!(count(&pool, "users").await?, 1);
    sqlx::query("delete from users").execute(&pool).await?;
    sqlx::query(
        "insert into users (id, email, display_name, language, status, role, created_at, updated_at)
         values (gen_random_uuid(), 'taken@example.org', 'R', 'bn', 'active', 'reader', now(), now())",
    )
    .execute(&pool)
    .await?;
    assert_eq!(
        seed(&pool, "Taken@Example.org", true).await?,
        SeedOutcome::EmailTaken
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_setup_link_sets_the_password_once_and_activates_the_admin() -> Result<(), Failure> {
    let pool = pool().await?;
    let (_, token) = created(seed(&pool, "owner@example.org", true).await?)?;
    let origin = MapSource::default().with("ELIBRARY_PUBLIC_ORIGIN", "https://library.test");
    let settings = http::Settings {
        key: VaultKey::from_bytes(&[5; 32])?,
        verifier: Verifier::new(ServiceName::parse("identity")?, KeyRing::default()),
        origin: PublicOrigin::load(&origin)?,
    };
    let app = http::routes_with(pool.clone(), settings).map_err(|error| error.to_string())?;
    let body = format!(r#"{{"token":"{token}","password":"correct horse battery"}}"#);
    let first = app.clone().oneshot(accept(&body)?).await?;
    assert_eq!(first.status(), StatusCode::OK);
    let status: String = sqlx::query_scalar("select status from users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(status, "active");
    let again = app.oneshot(accept(&body)?).await?;
    assert_ne!(again.status(), StatusCode::OK);
    Ok(())
}
