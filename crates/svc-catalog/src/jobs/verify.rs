//! The verify job (files.md, TST-CAT-020): re-hashes stored assets, least recently checked first,
//! a bounded batch per round, and records each finding in `asset_checks`. A missing, altered or
//! unreadable file is reported in the log; its version shows in `blocked_versions`, which restore
//! checks. The job never changes a version or an asset (REQ-CAT-032).

use platform_time::Instant;
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use super::{JobError, Stores};
use crate::blobs::{BlobId, BlobStore, Integrity};

/// Assets re-hashed per round (at most 32 x 50 MiB read, one file at a time).
pub const VERIFY_BATCH: i64 = 32;

/// What one verify round found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub checked: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    Intact,
    Missing,
    Altered,
    Unreadable,
}

impl Finding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Intact => "intact",
            Self::Missing => "missing",
            Self::Altered => "altered",
            Self::Unreadable => "unreadable",
        }
    }
}

struct DueAsset {
    id: Uuid,
    version_id: Uuid,
    sha256: BlobId,
}

/// One verify round at `now`.
///
/// # Errors
/// The database failed; findings recorded before stay recorded.
pub async fn verify(stores: &Stores, now: Instant) -> Result<VerifyReport, JobError> {
    let mut report = VerifyReport::default();
    for asset in due_assets(&stores.pool).await? {
        let finding = check_one(stores, &asset, now).await?;
        report.checked += 1;
        report.failed += usize::from(finding != Finding::Intact);
    }
    Ok(report)
}

/// Never-checked assets first, then the longest unchecked.
async fn due_assets(pool: &PgPool) -> Result<Vec<DueAsset>, sqlx::Error> {
    sqlx::query(
        "select a.id, a.version_id, a.sha256 from assets a
         left join asset_checks c on c.asset_id = a.id
         order by c.checked_at asc nulls first, a.id limit $1",
    )
    .bind(VERIFY_BATCH)
    .fetch_all(pool)
    .await?
    .iter()
    .map(due_asset)
    .collect()
}

fn due_asset(row: &PgRow) -> Result<DueAsset, sqlx::Error> {
    let text: String = row.try_get("sha256")?;
    let sha256 = BlobId::parse(&text)
        .ok_or_else(|| sqlx::Error::Decode("asset sha256 is not a SHA-256".into()))?;
    Ok(DueAsset {
        id: row.try_get("id")?,
        version_id: row.try_get("version_id")?,
        sha256,
    })
}

async fn check_one(stores: &Stores, asset: &DueAsset, now: Instant) -> Result<Finding, JobError> {
    let finding = finding_for(&stores.blobs, &asset.sha256).await;
    sqlx::query(
        "insert into asset_checks (asset_id, checked_at, outcome) values ($1, $2, $3)
         on conflict (asset_id) do update
         set checked_at = excluded.checked_at, outcome = excluded.outcome",
    )
    .bind(asset.id)
    .bind(now.to_offset_date_time())
    .bind(finding.as_str())
    .execute(&stores.pool)
    .await?;
    if finding != Finding::Intact {
        let outcome = finding.as_str();
        let (asset_id, version_id) = (asset.id, asset.version_id);
        tracing::warn!(%asset_id, %version_id, outcome, "a stored asset failed its check");
    }
    Ok(finding)
}

async fn finding_for(blobs: &BlobStore, id: &BlobId) -> Finding {
    match blobs.check(id).await {
        Ok(Integrity::Intact) => Finding::Intact,
        Ok(Integrity::Missing) => Finding::Missing,
        Ok(Integrity::Altered) => Finding::Altered,
        Err(error) => {
            tracing::warn!(kind = %error.kind(), "a stored asset could not be read");
            Finding::Unreadable
        }
    }
}
