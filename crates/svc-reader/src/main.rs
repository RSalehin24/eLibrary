//! Reader service. This stage: it follows catalog's events, builds the reading copies, and
//! serves the first signed-in route.

use axum::Router;
use platform_config::EnvSource;
use platform_http::ContractVersion;
use platform_internal_http::Caller;
use platform_obs::ServiceIdentity;
use platform_startup::{ServiceSpec, StartupError, run};
use platform_time::SystemClock;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::config::ReaderConfig;
use svc_reader::identity_link::IdentityLink;
use svc_reader::runner::{self, Loops};
use svc_reader::signed_in::{self, SignedIn};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// Starts the event loop and returns the signed-in routes; a bad setting stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let config = ReaderConfig::load(&EnvSource)?;
    let signed = SignedIn {
        pool: pool.clone(),
        packages: config.packages.clone(),
        verifier: config.verifier,
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(config.issuer.clone()),
            base: config.identity_base.clone(),
        },
    };
    let loops = Loops {
        pool,
        caller: Caller::new(config.issuer),
        catalog_base: config.catalog_base,
        identity_base: config.identity_base,
        packages: config.packages,
    };
    tokio::spawn(runner::run(loops));
    Ok(signed_in::routes(signed))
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
