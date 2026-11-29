//! The orphan sweep (files.md): a blob no `assets` row names, such as a staged file that was never
//! published or the raw form of a sanitized preview, is removed once it is older than the delay.
//! Temp files left by an interrupted write go after the same delay.

use std::collections::HashSet;
use std::time::Duration;

use platform_time::Instant;

use super::{JobError, SWEEP_LOCK, Stores, cutoff};
use crate::blobs::BlobId;

/// A blob no row names is removed this long after it was last written (files.md).
pub const ORPHAN_DELAY: Duration = Duration::from_hours(24);
/// Old blobs looked up per query and lock hold, so a publish waits at most one batch.
const BATCH: usize = 500;

/// What one sweep removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub removed_blobs: usize,
    pub removed_temp: usize,
}

/// One sweep at `now`.
///
/// # Errors
/// The database or the blob store failed; what was removed before stays removed.
pub async fn sweep(stores: &Stores, now: Instant) -> Result<SweepReport, JobError> {
    let before = cutoff(now, ORPHAN_DELAY);
    let removed_temp = stores.blobs.remove_temp_before(before).await?;
    let old = stores.blobs.written_before(before).await?;
    let mut removed_blobs = 0;
    for batch in old.chunks(BATCH) {
        removed_blobs += sweep_batch(stores, batch).await?;
    }
    Ok(SweepReport {
        removed_blobs,
        removed_temp,
    })
}

/// Removes the batch's unnamed blobs while holding the sweep lock exclusive.
async fn sweep_batch(stores: &Stores, batch: &[BlobId]) -> Result<usize, JobError> {
    let mut tx = stores.pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(SWEEP_LOCK)
        .execute(&mut *tx)
        .await?;
    let hashes: Vec<String> = batch.iter().map(|id| id.as_str().to_owned()).collect();
    let named: HashSet<String> =
        sqlx::query_scalar("select distinct sha256 from assets where sha256 = any($1)")
            .bind(&hashes)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let orphans: Vec<BlobId> = batch
        .iter()
        .filter(|id| !named.contains(id.as_str()))
        .cloned()
        .collect();
    let removed = orphans.len();
    stores.blobs.remove_all(orphans).await?;
    tx.commit().await?;
    Ok(removed)
}
