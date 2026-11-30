//! Catalog service: the shared startup, the public and internal routes, and the background jobs
//! (orphan sweep, verify).

use axum::Router;
use platform_config::EnvSource;
use platform_http::ContractVersion;
use platform_obs::ServiceIdentity;
use platform_startup::{ServiceSpec, StartupError, run};
use sqlx::PgPool;
use svc_catalog::jobs::{self, Stores};
use svc_catalog::{BlobStore, MIGRATIONS, http};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// Starts the jobs on the blob store named by `ELIBRARY_BLOB_ROOT` and returns the routes; a
/// missing or unusable blob root stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let blobs = BlobStore::from_config(&EnvSource)?;
    let stores = Stores {
        pool: pool.clone(),
        blobs: blobs.clone(),
    };
    tokio::spawn(reconcile_search(pool.clone()));
    tokio::spawn(jobs::run(stores));
    svc_catalog::account_events::start(pool.clone(), &EnvSource)?;
    http::routes(pool, blobs)
}

/// Makes the search index equal to what is visible, once, at startup; a failure is logged and
/// the service keeps serving (the next startup tries again).
async fn reconcile_search(pool: PgPool) {
    let done = async {
        let mut conn = pool.acquire().await?;
        svc_catalog::search_index::reconcile(&mut conn).await
    };
    match done.await {
        Ok(0) => {}
        Ok(rows) => tracing::info!(rows, "search index rebuilt"),
        Err(error) => tracing::error!(%error, "search index reconcile failed"),
    }
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    run(ServiceSpec {
        identity: ServiceIdentity {
            name: "catalog",
            version: env!("CARGO_PKG_VERSION"),
        },
        contract: ContractVersion(1),
        migrations: Some(&MIGRATIONS),
        public_routes: Router::new(),
        database_routes: Some(routes),
    })
    .await
}
