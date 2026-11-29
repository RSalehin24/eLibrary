//! Stores a curated document row and its review items (domain model section 5) in one
//! transaction. Idempotent: a document with the same hash as the request's latest one is
//! reported as existing and nothing is written, so a curate job that runs twice (a lease
//! expiry, a retry) leaves one document and one set of review items.

use std::collections::BTreeMap;

use platform_time::Instant;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("curated store database error: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("no such request")]
    NoRequest,
}

/// One thing a person must look at: the finding code and what it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub code: String,
    /// The review item kind, as the `review_items.kind` column spells it.
    pub kind: String,
    pub subject: String,
}

pub struct NewDocument<'a> {
    pub id: Uuid,
    pub request_id: Uuid,
    pub path: &'a str,
    pub hash: &'a str,
    pub ruleset_hash: &'a str,
    /// `ready` or `needs_review`.
    pub status: &'a str,
    pub findings: &'a [Finding],
    pub at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    Created {
        version_no: i32,
        id: Uuid,
    },
    /// The request's latest document has this hash already.
    Existing {
        version_no: i32,
        id: Uuid,
    },
}

const LATEST: &str = "select id, version_no, doc_hash from curated_documents
    where request_id = $1 order by version_no desc limit 1";

const INSERT_DOCUMENT: &str = "insert into curated_documents
    (id, request_id, version_no, doc_path, doc_hash, ruleset_hash, validation_status, issues, created_at)
    values ($1, $2, $3, $4, $5, $6, $7, $8, $9)";

const INSERT_ITEM: &str = "insert into review_items
    (id, request_id, curated_document_id, kind, payload, created_at)
    values ($1, $2, $3, $4, $5, $6)";

fn issues_json(findings: &[Finding]) -> serde_json::Value {
    let items = findings
        .iter()
        .map(|f| serde_json::json!({ "code": f.code, "kind": f.kind, "subject": f.subject }));
    serde_json::Value::Array(items.collect())
}

/// Findings grouped by review kind, kinds in name order.
fn by_kind(findings: &[Finding]) -> BTreeMap<&str, Vec<&Finding>> {
    let mut groups: BTreeMap<&str, Vec<&Finding>> = BTreeMap::new();
    for finding in findings {
        groups
            .entry(finding.kind.as_str())
            .or_default()
            .push(finding);
    }
    groups
}

async fn lock_request(tx: &mut PgConnection, request_id: Uuid) -> Result<(), StoreError> {
    let locked = sqlx::query("select 1 from requests where id = $1 for update")
        .bind(request_id)
        .fetch_optional(tx)
        .await?;
    locked.map(|_| ()).ok_or(StoreError::NoRequest)
}

/// The request's latest document: its id, version number and hash.
async fn latest(
    tx: &mut PgConnection,
    request_id: Uuid,
) -> Result<Option<(Uuid, i32, String)>, StoreError> {
    let Some(row) = sqlx::query(LATEST)
        .bind(request_id)
        .fetch_optional(tx)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some((
        row.try_get("id")?,
        row.try_get("version_no")?,
        row.try_get("doc_hash")?,
    )))
}

async fn insert_document(
    tx: &mut PgConnection,
    new: &NewDocument<'_>,
    version_no: i32,
) -> Result<(), StoreError> {
    sqlx::query(INSERT_DOCUMENT)
        .bind(new.id)
        .bind(new.request_id)
        .bind(version_no)
        .bind(new.path)
        .bind(new.hash)
        .bind(new.ruleset_hash)
        .bind(new.status)
        .bind(issues_json(new.findings))
        .bind(new.at.to_offset_date_time())
        .execute(tx)
        .await?;
    Ok(())
}

async fn insert_items(
    tx: &mut PgConnection,
    new: &NewDocument<'_>,
    new_id: &(dyn Fn() -> Uuid + Sync),
) -> Result<(), StoreError> {
    for (kind, group) in by_kind(new.findings) {
        let owned: Vec<Finding> = group.into_iter().cloned().collect();
        sqlx::query(INSERT_ITEM)
            .bind(new_id())
            .bind(new.request_id)
            .bind(new.id)
            .bind(kind)
            .bind(issues_json(&owned))
            .bind(new.at.to_offset_date_time())
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Stores the document and one review item per finding kind, with ids from `new_id`.
///
/// # Errors
/// [`StoreError`] on a database error or an unknown request.
pub async fn store(
    pool: &PgPool,
    new: &NewDocument<'_>,
    new_id: &(dyn Fn() -> Uuid + Sync),
) -> Result<Stored, StoreError> {
    let mut tx = pool.begin().await?;
    lock_request(&mut tx, new.request_id).await?;
    let previous = latest(&mut tx, new.request_id).await?;
    let same = previous
        .as_ref()
        .filter(|(_, _, hash)| hash == new.hash)
        .map(|(id, version_no, _)| Stored::Existing {
            version_no: *version_no,
            id: *id,
        });
    if let Some(existing) = same {
        return Ok(existing);
    }
    let version_no = previous.map_or(1, |(_, n, _)| n + 1);
    insert_document(&mut tx, new, version_no).await?;
    insert_items(&mut tx, new, new_id).await?;
    tx.commit().await?;
    Ok(Stored::Created {
        version_no,
        id: new.id,
    })
}
