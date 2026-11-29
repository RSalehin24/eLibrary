//! Catalog's background jobs (files.md): the orphan sweep and the verify job. Each runs in
//! rounds; a failed round is logged by class only and the next round tries again.

mod sweep;
mod verify;

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use platform_time::{Clock, Instant, SystemClock};
use sqlx::PgPool;

use crate::blobs::BlobStore;

pub use sweep::{ORPHAN_DELAY, SweepReport, sweep};
pub use verify::{VERIFY_BATCH, VerifyReport, verify};

/// Key of the Postgres advisory lock the sweep takes exclusive and publish takes shared: a blob is
/// removed only while no publish is between reading it and committing the row that names it.
pub const SWEEP_LOCK: i64 = 0x6361_745f_7377_6565;
const SWEEP_PAUSE: Duration = Duration::from_hours(1);
const VERIFY_PAUSE: Duration = Duration::from_mins(5);

/// The database and the blob store the jobs work on.
#[derive(Debug, Clone)]
pub struct Stores {
    pub pool: PgPool,
    pub blobs: BlobStore,
}

#[derive(Debug)]
pub enum JobError {
    Database(sqlx::Error),
    Disk(std::io::Error),
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(f, "database: {error}"),
            Self::Disk(error) => write!(f, "blob store: {error}"),
        }
    }
}

impl std::error::Error for JobError {}

impl From<sqlx::Error> for JobError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<std::io::Error> for JobError {
    fn from(error: std::io::Error) -> Self {
        Self::Disk(error)
    }
}

/// Runs both jobs for as long as the process lives.
pub async fn run(stores: Stores) {
    tokio::join!(sweep_rounds(&stores), verify_rounds(&stores));
}

async fn sweep_rounds(stores: &Stores) {
    loop {
        match sweep(stores, SystemClock.now()).await {
            Ok(report) => tracing::info!(?report, "orphan sweep done"),
            Err(error) => tracing::warn!(%error, "orphan sweep failed"),
        }
        tokio::time::sleep(SWEEP_PAUSE).await;
    }
}

async fn verify_rounds(stores: &Stores) {
    loop {
        match verify(stores, SystemClock.now()).await {
            Ok(report) => tracing::info!(?report, "asset verify done"),
            Err(error) => tracing::warn!(%error, "asset verify failed"),
        }
        tokio::time::sleep(VERIFY_PAUSE).await;
    }
}

/// `now` minus `delay` as a file time; out of range gives the epoch, so nothing counts as old.
fn cutoff(now: Instant, delay: Duration) -> SystemTime {
    UNIX_EPOCH
        .checked_add(Duration::from_millis(now.unix_millis()))
        .and_then(|time| time.checked_sub(delay))
        .unwrap_or(UNIX_EPOCH)
}
