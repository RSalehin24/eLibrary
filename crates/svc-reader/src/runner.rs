//! The background loop: pull catalog events, build the copies that are due, then sleep. A failure
//! is logged by class only and the next round tries again.

use std::time::Duration;

use platform_internal_http::Caller;
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;

use crate::build::{Outcome, Worker, work_once};
use crate::events::{Hub, pull_all};
use crate::identity_events::{IdentityHub, pull_all as pull_identity};
use crate::package_store::PackageStore;
use crate::resync::resync;

const ROUND_PAUSE: Duration = Duration::from_secs(5);

/// Everything one reader instance needs to run its loop.
pub struct Loops {
    pub pool: PgPool,
    pub caller: Caller,
    pub catalog_base: String,
    pub identity_base: String,
    pub packages: PackageStore,
}

/// Builds due copies one after the other, at most this many per round.
const BUILDS_PER_ROUND: usize = 5;

/// The catalog pull; a failure is logged and counts as zero.
async fn pull_catalog(loops: &Loops) -> usize {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
        catalog_base: &loops.catalog_base,
    };
    match pull_all(hub, SystemClock.now()).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(error = %error, "catalog event pull failed");
            0
        }
    }
}

/// The identity pull (D-138); a failure is logged and counts as zero.
async fn pull_accounts(loops: &Loops) -> usize {
    let hub = IdentityHub {
        pool: &loops.pool,
        caller: &loops.caller,
        identity_base: &loops.identity_base,
    };
    match pull_identity(hub, SystemClock.now()).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(error = %error, "identity event pull failed");
            0
        }
    }
}

/// One round: the catalog and identity pulls, then the due builds.
pub async fn round(loops: &Loops) -> usize {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
        catalog_base: &loops.catalog_base,
    };
    let pulled = pull_catalog(loops).await + pull_accounts(loops).await;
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

/// The startup resync (D-137); true once it completed. A failure is logged and tried again next
/// round, so a catalog that is still starting does not stop the reader.
async fn resync_once(loops: &Loops) -> bool {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
        catalog_base: &loops.catalog_base,
    };
    match resync(hub, SystemClock.now()).await {
        Ok(report) => {
            tracing::info!(?report, "startup resync finished");
            true
        }
        Err(error) => {
            tracing::warn!(error = %error, "startup resync failed, will retry");
            false
        }
    }
}

/// Runs rounds until the process stops; the first completed round follows a completed resync.
pub async fn run(loops: Loops) {
    let mut synced = false;
    loop {
        synced = synced || resync_once(&loops).await;
        round(&loops).await;
        tokio::time::sleep(ROUND_PAUSE).await;
    }
}
