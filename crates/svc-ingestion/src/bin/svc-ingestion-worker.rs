//! Ingestion worker: the shared startup, then the job loop (claim, run, settle, reap). It has
//! no public routes and uses the `ingestion` database. The `curate` executor is registered only when
//! `ELIBRARY_INGESTION_DATA_ROOT` and `ELIBRARY_RULESET_DIR` are set; any other job ends `failed`
//! with `no_executor`. Nothing creates jobs until the request API exists.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use platform_config::EnvSource;
use platform_http::ContractVersion;
use platform_obs::ServiceIdentity;
use platform_random::{OsRandom, uuid_v7};
use platform_startup::{ServiceSpec, StartupError, run};
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::curate::Curate;
use svc_ingestion::curate_config::CurateConfig;
use svc_ingestion::queue::Kind;
use svc_ingestion::ruleset::load;
use svc_ingestion::runner::{self, Pace};
use svc_ingestion::worker::{Executor, Worker, checked};
use uuid::Uuid;

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// The job lease (state machines section 3: 120 s, provisional).
const LEASE: Duration = Duration::from_secs(120);

fn new_id() -> Uuid {
    // Only fails when the operating system has no randomness; a nil id then fails the insert
    // and the job is retried by its lease.
    uuid_v7(SystemClock.now().unix_millis(), &OsRandom).unwrap_or_else(|_| Uuid::nil())
}

/// The job executors this worker can run. `curate` needs its data root and a ruleset
/// directory; with neither configured it is left out and a curate job fails `no_executor`.
fn executors(pool: &PgPool) -> Result<HashMap<Kind, Arc<dyn Executor>>, BuildError> {
    let mut all: HashMap<Kind, Arc<dyn Executor>> = HashMap::new();
    if let Some(config) = CurateConfig::load(&EnvSource)? {
        let curate = Curate {
            pool: pool.clone(),
            root: config.data_root,
            ruleset: Arc::new(load(&config.ruleset_dir)?),
            clock: Arc::new(SystemClock),
            ids: Arc::new(new_id),
        };
        all.insert(Kind::Curate, Arc::new(curate));
    }
    Ok(all)
}

/// Starts the job loop and returns no routes; a worker that cannot run stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let executors = executors(&pool)?;
    let worker = Worker {
        pool,
        name: format!("ingestion-worker-{}", std::process::id()),
        lease: LEASE,
        clock: Arc::new(SystemClock),
        ids: Arc::new(new_id),
        executors,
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
