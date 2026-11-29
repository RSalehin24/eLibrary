//! The background loop: pull catalog events, then sleep. A failure is logged by class only and
//! the next round tries again.

use std::time::Duration;

use platform_internal_http::Caller;
use platform_time::{Clock, SystemClock};
use sqlx::PgPool;

use crate::events::{Hub, pull_all};

const ROUND_PAUSE: Duration = Duration::from_secs(5);

/// Everything one reader instance needs to run its loop.
pub struct Loops {
    pub pool: PgPool,
    pub caller: Caller,
    pub catalog_base: String,
}

/// One round: the catalog pull; a failing step is logged and counts as zero.
pub async fn round(loops: &Loops) -> usize {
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

/// Runs rounds until the process stops.
pub async fn run(loops: Loops) {
    loop {
        round(&loops).await;
        tokio::time::sleep(ROUND_PAUSE).await;
    }
}
