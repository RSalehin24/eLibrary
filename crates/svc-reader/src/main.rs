//! Reader service. This stage: it follows catalog's events and keeps the reading-copy table and
//! the build queue current. No public routes yet.

use axum::Router;
use platform_config::EnvSource;
use platform_http::ContractVersion;
use platform_internal_http::Caller;
use platform_obs::ServiceIdentity;
use platform_startup::{ServiceSpec, StartupError, run};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::config::ReaderConfig;
use svc_reader::runner::{self, Loops};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// Starts the event loop and returns the (still empty) routes; a bad setting stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let config = ReaderConfig::load(&EnvSource)?;
    let loops = Loops {
        pool,
        caller: Caller::new(config.issuer),
        catalog_base: config.catalog_base,
        packages: config.packages,
    };
    tokio::spawn(runner::run(loops));
    Ok(Router::new())
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    run(ServiceSpec {
        identity: ServiceIdentity {
            name: "reader",
            version: env!("CARGO_PKG_VERSION"),
        },
        contract: ContractVersion(1),
        migrations: Some(&MIGRATIONS),
        public_routes: Router::new(),
        database_routes: Some(routes),
    })
    .await
}
