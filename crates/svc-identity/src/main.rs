//! Identity service binary: the service itself, or a host command (`seed-first-admin`).

use std::io::Write;
use std::process::ExitCode;

use axum::Router;
use platform_http::ContractVersion;
use platform_obs::ServiceIdentity;
use platform_startup::{ServiceSpec, StartupError, run};
use svc_identity::host_cli::{SEED_COMMAND, run_seed_first_admin};
use svc_identity::{MIGRATIONS, http};

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.split_first() {
        Some((command, rest)) if command == SEED_COMMAND => finish(host(rest).await),
        _ => finish(service().await),
    }
}

async fn host(args: &[String]) -> Result<(), String> {
    run_seed_first_admin(args).await.map_err(|e| e.to_string())
}

async fn service() -> Result<(), String> {
    serve().await.map_err(|e| e.to_string())
}

/// Reports a failure on stderr and turns the result into the exit code.
fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            writeln!(std::io::stderr(), "{message}").ok();
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> Result<(), StartupError> {
    run(ServiceSpec {
        identity: ServiceIdentity {
            name: "identity",
            version: env!("CARGO_PKG_VERSION"),
        },
        contract: ContractVersion(1),
        migrations: Some(&MIGRATIONS),
        public_routes: Router::new(),
        database_routes: Some(http::routes),
    })
    .await
}
