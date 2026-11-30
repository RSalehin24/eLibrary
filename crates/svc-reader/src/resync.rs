//! The startup resync (reader state machine "Startup resync"; D-137): events are the trigger, not
//! the only source. At startup the reader lists catalog's visible books, queues a build for each
//! (book, version) it has no copy of, and withdraws live copies catalog no longer lists. The
//! listing carries the EPUB hash, so a resynced copy is verified like any other.
//!
//! Every step is the idempotent handler the events use, so running it twice, or while events
//! flow, changes nothing the events would not.

use std::collections::BTreeSet;
use std::time::Duration;

use platform_internal_http::SignedCall;
use platform_time::Instant;
use serde::Deserialize;
use uuid::Uuid;

use crate::copies::{Change, apply};
use crate::events::{Hub, PullError};

const PAGE_LIMIT: u32 = 500;
/// At most this many pages (250,000 books); a longer listing is a fault, not a catalog.
const MAX_PAGES: usize = 500;
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// What a resync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResyncReport {
    pub listed: usize,
    /// Copies queued for a build.
    pub queued: usize,
    /// Live copies withdrawn because catalog no longer lists them.
    pub withdrawn: usize,
}

#[derive(Deserialize)]
struct Listing {
    items: Vec<Listed>,
    next: Option<Uuid>,
}

#[derive(Deserialize)]
struct Listed {
    id: Uuid,
    slug: String,
    version_id: Uuid,
    epub_sha256: String,
}

/// Lists catalog's visible books and brings the copies in line.
///
/// # Errors
/// [`PullError`] when catalog fails or answers badly or the database fails; nothing is withdrawn
/// unless the whole listing was read.
pub async fn resync(hub: Hub<'_>, now: Instant) -> Result<ResyncReport, PullError> {
    let mut report = ResyncReport {
        listed: 0,
        queued: 0,
        withdrawn: 0,
    };
    let mut listed: BTreeSet<(Uuid, Uuid)> = BTreeSet::new();
    // `Some(after)` is a page still to read, `after` being the id it follows.
    let mut next = Some(None);
    let mut pages = 0;
    while let Some(after) = next.filter(|_| pages < MAX_PAGES) {
        next = read_page(hub, now, (after, &mut listed, &mut report))
            .await?
            .map(Some);
        pages += 1;
    }
    if next.is_some() {
        return Err(PullError::Malformed);
    }
    report.withdrawn = withdraw_unlisted(hub, now, &listed).await?;
    Ok(report)
}

/// Reads and applies the page after `after`; the id the next page follows, if there is one.
async fn read_page(
    hub: Hub<'_>,
    now: Instant,
    (after, listed, report): (Option<Uuid>, &mut BTreeSet<(Uuid, Uuid)>, &mut ResyncReport),
) -> Result<Option<Uuid>, PullError> {
    let page = fetch(hub, (after, now)).await?;
    report.queued += queue_page(hub, now, &page.items).await?;
    report.listed += page.items.len();
    listed.extend(page.items.iter().map(|i| (i.id, i.version_id)));
    Ok(page.next)
}

async fn queue_page(hub: Hub<'_>, now: Instant, items: &[Listed]) -> Result<usize, PullError> {
    let mut transaction = hub.pool.begin().await?;
    let mut queued = 0;
    for item in items {
        let change = Change::Published {
            book: item.id,
            version: item.version_id,
            slug: item.slug.clone(),
            epub_sha256: item.epub_sha256.clone(),
        };
        queued += usize::from(apply(&mut transaction, now, &change).await?);
    }
    transaction.commit().await?;
    Ok(queued)
}

/// Withdraws every live copy whose (book, version) is not in `listed`.
async fn withdraw_unlisted(
    hub: Hub<'_>,
    now: Instant,
    listed: &BTreeSet<(Uuid, Uuid)>,
) -> Result<usize, PullError> {
    let live: Vec<(Uuid, Uuid)> =
        sqlx::query_as("select book_id, version_id from reading_copies where state <> 'withdrawn'")
            .fetch_all(hub.pool)
            .await?;
    let gone: Vec<(Uuid, Uuid)> = live.into_iter().filter(|c| !listed.contains(c)).collect();
    let mut transaction = hub.pool.begin().await?;
    let mut withdrawn = 0;
    for (book, version) in gone {
        let change = Change::Unpublished {
            book,
            version: Some(version),
        };
        withdrawn += usize::from(apply(&mut transaction, now, &change).await?);
    }
    transaction.commit().await?;
    Ok(withdrawn)
}

async fn fetch(hub: Hub<'_>, (after, now): (Option<Uuid>, Instant)) -> Result<Listing, PullError> {
    let cursor = after.map_or_else(String::new, |id| format!("&after={id}"));
    let url = format!(
        "{}/internal/books?limit={PAGE_LIMIT}{cursor}",
        hub.catalog_base
    );
    let reply = hub
        .caller
        .call(SignedCall {
            method: axum::http::Method::GET,
            url: &url,
            callee: "catalog",
            timeout: CALL_TIMEOUT,
            now,
            body: None,
        })
        .await
        .map_err(|_| PullError::Unreachable)?;
    if reply.status.as_u16() != 200 {
        return Err(PullError::Status(reply.status.as_u16()));
    }
    serde_json::from_slice(&reply.body).map_err(|_| PullError::Malformed)
}
