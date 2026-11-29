//! The build worker (reading-copy.md): claim one job, fetch the EPUB from catalog, build the
//! package ([`crate::make`]) and record the copy Ready ([`crate::ready`]). A permanent error ends
//! the copy Failed with a typed `error_code`; a transient one waits out a backoff and tries
//! again, up to six attempts ([`crate::retry`]).

use std::time::Duration;

use axum::http::Method;
use platform_internal_http::SignedCall;
use platform_time::Instant;
use sqlx::PgPool;
use uuid::Uuid;

use crate::events::Hub;
use crate::make::{Source, make_package};
use crate::package_store::PackageStore;
use crate::ready::{Finish, finish};
use crate::retry::wait_after;

/// How long a claim holds before another worker may take the job (a crashed build is retried).
pub const LEASE: Duration = Duration::from_secs(300);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// The EPUB size cap (reading-copy.md step 1).
const EPUB_CAP: usize = 50 * 1024 * 1024;
const CATALOG: &str = "catalog";

/// A job taken from the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub book: Uuid,
    pub version: Uuid,
    /// This attempt, counting from 1.
    pub attempt: i32,
}

/// What a worker needs: the event hub (database, signed caller, catalog) and the package files.
#[derive(Clone, Copy)]
pub struct Worker<'a> {
    pub hub: Hub<'a>,
    pub packages: &'a PackageStore,
}

/// A claimed job with what the build needs to know about its copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub claim: Claim,
    /// The hash the EPUB must have.
    pub sha: String,
    pub slug: String,
}

/// What one call of [`work_once`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No job was due.
    Idle,
    /// The package is written and the copy is Ready.
    Ready(Claim),
    /// A newer copy of the book was already Ready, so this one was Withdrawn.
    Superseded(Claim),
    /// The copy was no longer Building when the build finished; nothing changed.
    Abandoned(Claim),
    /// A transient error; the job is due again after the backoff.
    Retry(Claim),
    /// The copy is Failed with this code and its job is gone.
    Failed(Claim, &'static str),
}

/// Why a build step stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Transient,
    Permanent(&'static str),
}

/// Takes the oldest due job of a Building copy and counts the attempt. Two workers never take
/// the same job.
///
/// # Errors
/// The database failed; nothing was claimed.
pub async fn claim(pool: &PgPool, now: Instant) -> Result<Option<Job>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((book, version, attempt, sha, slug)) = take_job(&mut transaction, now).await? else {
        return Ok(None);
    };
    sqlx::query(
        "update reading_copies set attempts = least($3, 10), updated_at = $4
         where book_id = $1 and version_id = $2",
    )
    .bind(book)
    .bind(version)
    .bind(attempt)
    .bind(now.to_offset_date_time())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let claimed = Claim {
        book,
        version,
        attempt,
    };
    Ok(Some(Job {
        claim: claimed,
        sha,
        slug,
    }))
}

type Taken = (Uuid, Uuid, i32, String, String);

/// Leases the oldest due job of a Building copy; rows another worker holds are skipped.
async fn take_job(
    connection: &mut sqlx::PgConnection,
    now: Instant,
) -> Result<Option<Taken>, sqlx::Error> {
    let until = now.checked_add(LEASE).unwrap_or(now);
    sqlx::query_as(
        "with next as (
             select j.book_id, j.version_id from copy_jobs j
             join reading_copies c using (book_id, version_id)
             where c.state = 'building' and (j.claimed_until is null or j.claimed_until <= $1)
             order by j.queued_at, j.book_id, j.version_id
             limit 1 for update of j skip locked)
         update copy_jobs j set claimed_until = $2, attempts = j.attempts + 1
         from next, reading_copies c
         where j.book_id = next.book_id and j.version_id = next.version_id
           and c.book_id = j.book_id and c.version_id = j.version_id
         returning j.book_id, j.version_id, j.attempts, c.epub_sha256, c.slug",
    )
    .bind(now.to_offset_date_time())
    .bind(until.to_offset_date_time())
    .fetch_optional(connection)
    .await
}

/// Claims one job and runs it to the end.
///
/// # Errors
/// The database failed; a job claimed before that is retried when its lease ends.
pub async fn work_once(worker: Worker<'_>, now: Instant) -> Result<Outcome, sqlx::Error> {
    let pool = worker.hub.pool;
    let Some(job) = claim(pool, now).await? else {
        return Ok(Outcome::Idle);
    };
    let claimed = job.claim;
    match fetch_and_make(worker, job, now).await {
        Ok(done) => Ok(recorded(
            claimed,
            finish(pool, claimed, (&done, now)).await?,
        )),
        Err(Stop::Permanent(code)) => fail(pool, (claimed, code), now).await,
        Err(Stop::Transient) => retry(pool, claimed, now).await,
    }
}

fn recorded(claim: Claim, result: Finish) -> Outcome {
    match result {
        Finish::Ready => Outcome::Ready(claim),
        Finish::Replaced => Outcome::Superseded(claim),
        Finish::Gone => Outcome::Abandoned(claim),
    }
}

async fn fetch_and_make(
    worker: Worker<'_>,
    job: Job,
    now: Instant,
) -> Result<crate::ready::Done, Stop> {
    let body = fetch_epub(worker.hub, job.claim, now).await?;
    let source = Source {
        book: job.claim.book,
        version: job.claim.version,
        sha: job.sha,
        slug: job.slug,
    };
    let packages = worker.packages.clone();
    tokio::task::spawn_blocking(move || make_package(&body, &source, &packages))
        .await
        .map_err(|_| Stop::Permanent("internal_error"))?
}

/// The EPUB bytes of the claimed version, from catalog.
async fn fetch_epub(hub: Hub<'_>, claim: Claim, now: Instant) -> Result<Vec<u8>, Stop> {
    let url = format!(
        "{}/internal/books/{}/versions/{}/epub",
        hub.catalog_base, claim.book, claim.version
    );
    let call = SignedCall {
        method: Method::GET,
        url: &url,
        callee: CATALOG,
        timeout: FETCH_TIMEOUT,
        now,
        body: None,
    };
    let reply = hub
        .caller
        .call_with_limit(call, EPUB_CAP)
        .await
        .map_err(|_| Stop::Transient)?;
    match reply.status.as_u16() {
        200 => Ok(reply.body),
        404 => Err(Stop::Permanent("source_missing")),
        _ => Err(Stop::Transient),
    }
}

/// Ends the copy Failed (only if it is still Building) and drops its job.
async fn fail(
    pool: &PgPool,
    (claim, code): (Claim, &'static str),
    now: Instant,
) -> Result<Outcome, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "update reading_copies set state = 'failed', error_code = $3, updated_at = $4
         where book_id = $1 and version_id = $2 and state = 'building'",
    )
    .bind(claim.book)
    .bind(claim.version)
    .bind(code)
    .bind(now.to_offset_date_time())
    .execute(&mut *transaction)
    .await?;
    sqlx::query("delete from copy_jobs where book_id = $1 and version_id = $2")
        .bind(claim.book)
        .bind(claim.version)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(Outcome::Failed(claim, code))
}

/// Schedules the next attempt after the backoff, or fails the copy when the attempts are used up.
async fn retry(pool: &PgPool, claim: Claim, now: Instant) -> Result<Outcome, sqlx::Error> {
    let Some(wait) = wait_after(claim.attempt) else {
        return fail(pool, (claim, "fetch_failed"), now).await;
    };
    let due = now.checked_add(wait).unwrap_or(now).to_offset_date_time();
    sqlx::query("update copy_jobs set claimed_until = $3 where book_id = $1 and version_id = $2")
        .bind(claim.book)
        .bind(claim.version)
        .bind(due)
        .execute(pool)
        .await?;
    Ok(Outcome::Retry(claim))
}
