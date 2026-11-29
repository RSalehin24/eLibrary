//! Ingestion API: validates, records and enqueues; the worker binary runs the jobs. This stage:
//! the first signed-in routes (request list and one request).

use axum::Router;
use platform_config::EnvSource;
use platform_http::ContractVersion;
use platform_internal_http::Caller;
use platform_obs::ServiceIdentity;
use platform_startup::{ServiceSpec, StartupError, run};
use platform_time::SystemClock;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::api_config::ApiConfig;
use svc_ingestion::identity_link::IdentityLink;
use svc_ingestion::signed_in::{self, SignedIn};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// The signed-in routes; a bad setting stops startup.
fn routes(pool: PgPool) -> Result<Router, BuildError> {
    let config = ApiConfig::load(&EnvSource)?;
    Ok(signed_in::routes(SignedIn {
        pool,
        verifier: config.verifier,
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(config.issuer),
            base: config.identity_base,
        },
        source_hosts: config.source_hosts,
    }))
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    run(ServiceSpec {
        identity: ServiceIdentity {
            name: "ingestion",
            version: env!("CARGO_PKG_VERSION"),
        },
        contract: ContractVersion(1),
        migrations: Some(&MIGRATIONS),
        public_routes: Router::new(),
        database_routes: Some(routes),
    })
    .await
}
