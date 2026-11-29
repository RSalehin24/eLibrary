//! Ingestion worker: the shared startup, then the job loop (claim, run, settle, reap). It has
//! no public routes and uses the `ingestion` database. No executors are registered yet, so a
//! job of any kind would end `failed` with `no_executor`; nothing creates jobs until the API
//! and the first executor exist.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use platform_http::ContractVersion;
use platform_obs::ServiceIdentity;
use platform_random::{OsRandom, uuid_v7};
use platform_startup::{ServiceSpec, StartupError, run};
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::runner::{self, Pace};
use svc_ingestion::worker::{Worker, checked};
use uuid::Uuid;

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// The job lease (state machines section 3: 120 s, provisional).
const LEASE: Duration = Duration::from_secs(120);

fn new_id() -> Uuid {
    // Only fails when the operating system has no randomness; a nil id then fails the insert
    // and the job is retried by its lease.
    uuid_v7(SystemClock.now().unix_millis(), &OsRandom).unwrap_or_else(|_| Uuid::nil())
}

/// Starts the job loop and returns no routes; a worker that cannot run stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let worker = Worker {
        pool,
        name: format!("ingestion-worker-{}", std::process::id()),
        lease: LEASE,
        clock: Arc::new(SystemClock),
        ids: Arc::new(new_id),
        executors: HashMap::new(),
    };
    let worker = checked(worker)?;
    tokio::spawn(runner::run(worker, Pace::default()));
    Ok(Router::new())
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    run(ServiceSpec {
        identity: ServiceIdentity {
            name: "ingestion-worker",
            version: env!("CARGO_PKG_VERSION"),
        },
        contract: ContractVersion(1),
        migrations: Some(&MIGRATIONS),
        public_routes: Router::new(),
        database_routes: Some(routes),
    })
    .await
}
