//! The background loop: pull catalog events, build the copies that are due, then sleep. A failure
//! is logged by class only and the next round tries again.

use std::time::Duration;

use platform_internal_http::Caller;
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;

use crate::build::{Outcome, Worker, work_once};
use crate::events::{Hub, pull_all};
use crate::package_store::PackageStore;

const ROUND_PAUSE: Duration = Duration::from_secs(5);

/// Everything one reader instance needs to run its loop.
pub struct Loops {
    pub pool: PgPool,
    pub caller: Caller,
    pub catalog_base: String,
    pub packages: PackageStore,
}

/// Builds due copies one after the other, at most this many per round.
const BUILDS_PER_ROUND: usize = 5;

/// One round: the catalog pull, then the due builds; a failing step is logged and counts as zero.
pub async fn round(loops: &Loops) -> usize {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
        catalog_base: &loops.catalog_base,
    };
    let pulled = match pull_all(hub, SystemClock.now()).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(error = %error, "catalog event pull failed");
            0
        }
    };
    pulled
        + build_due(Worker {
            hub,
            packages: &loops.packages,
        })
        .await
}

/// Runs due builds until none is left or the round's limit is reached; returns how many ran.
async fn build_due(worker: Worker<'_>) -> usize {
    let mut ran = 0;
    while ran < BUILDS_PER_ROUND && build_one(worker).await {
        ran += 1;
    }
    ran
}

/// Runs one due build; false when there was none or the database failed.
async fn build_one(worker: Worker<'_>) -> bool {
    match work_once(worker, SystemClock.now()).await {
        Ok(Outcome::Idle) => false,
        Ok(outcome) => {
            log_outcome(&outcome);
            true
        }
        Err(error) => {
            tracing::warn!(error = %error, "copy build failed to record");
            false
        }
    }
}

fn log_outcome(outcome: &Outcome) {
    match outcome {
        Outcome::Failed(claim, code) => {
            tracing::warn!(book = %claim.book, version = %claim.version, code, "copy build failed");
        }
        Outcome::Retry(claim) => {
            tracing::info!(book = %claim.book, version = %claim.version, attempt = claim.attempt, "copy build will retry");
        }
        Outcome::Ready(claim) | Outcome::Superseded(claim) | Outcome::Abandoned(claim) => {
            tracing::info!(book = %claim.book, version = %claim.version, ?outcome, "copy build finished");
        }
        Outcome::Idle => {}
    }
}

/// Runs rounds until the process stops.
pub async fn run(loops: Loops) {
    loop {
        round(&loops).await;
        tokio::time::sleep(ROUND_PAUSE).await;
    }
}
