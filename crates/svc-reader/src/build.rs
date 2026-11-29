//! The build worker, first half of the pipeline (reading-copy.md steps 1 and 2): claim one job,
//! fetch the EPUB from catalog, check it against the hash the publish event named, read its
//! structure. A permanent error ends the copy Failed with a typed `error_code`; a transient one
//! waits out a backoff and tries again, up to [`MAX_ATTEMPTS`]. The sections, the package and
//! the Ready transition come with the next step, so a parsed job stays claimed for now.

use std::time::Duration;

use axum::http::Method;
use platform_internal_http::SignedCall;
use platform_time::Instant;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::epub::{Structure, parse};
use crate::epub_zip::Limits;
use crate::events::Hub;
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

/// What one call of [`work_once`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No job was due.
    Idle,
    /// The EPUB is fetched, matches its hash and parses; the job stays claimed for the next stage.
    Parsed(Claim, Box<Structure>),
    /// A transient error; the job is due again after the backoff.
    Retry(Claim),
    /// The copy is Failed with this code and its job is gone.
    Failed(Claim, &'static str),
}

/// Why a build step stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Transient,
    Permanent(&'static str),
}

/// Takes the oldest due job of a Building copy and counts the attempt. Two workers never take
/// the same job. Returns the claim and the hash the EPUB must have.
///
/// # Errors
/// The database failed; nothing was claimed.
pub async fn claim(pool: &PgPool, now: Instant) -> Result<Option<(Claim, String)>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((book, version, attempt, sha)) = take_job(&mut transaction, now).await? else {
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
    Ok(Some((claimed, sha)))
}

type Taken = (Uuid, Uuid, i32, String);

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
         returning j.book_id, j.version_id, j.attempts, c.epub_sha256",
    )
    .bind(now.to_offset_date_time())
    .bind(until.to_offset_date_time())
    .fetch_optional(connection)
    .await
}

/// Claims one job and runs it as far as this stage goes.
///
/// # Errors
/// The database failed; a job claimed before that is retried when its lease ends.
pub async fn work_once(hub: Hub<'_>, now: Instant) -> Result<Outcome, sqlx::Error> {
    let Some((claimed, sha)) = claim(hub.pool, now).await? else {
        return Ok(Outcome::Idle);
    };
    match fetch_and_parse(hub, (claimed, &sha), now).await {
        Ok(structure) => Ok(Outcome::Parsed(claimed, Box::new(structure))),
        Err(Stop::Permanent(code)) => fail(hub.pool, (claimed, code), now).await,
        Err(Stop::Transient) => retry(hub.pool, claimed, now).await,
    }
}

async fn fetch_and_parse(
    hub: Hub<'_>,
    (claim, sha): (Claim, &str),
    now: Instant,
) -> Result<Structure, Stop> {
    let url = format!(
        "{}/internal/books/{}/versions/{}/epub",
        hub.catalog_base, claim.book, claim.version
    );
    let reply = hub
        .caller
        .call_with_limit(
            SignedCall {
                method: Method::GET,
                url: &url,
                callee: CATALOG,
                timeout: FETCH_TIMEOUT,
                now,
                body: None,
            },
            EPUB_CAP,
        )
        .await
        .map_err(|_| Stop::Transient)?;
    match reply.status.as_u16() {
        200 => {}
        404 => return Err(Stop::Permanent("source_missing")),
        _ => return Err(Stop::Transient),
    }
    let expected = sha.to_owned();
    tokio::task::spawn_blocking(move || check_and_parse(&reply.body, &expected))
        .await
        .map_err(|_| Stop::Permanent("internal_error"))?
}

/// The CPU part: hash the bytes against the event's hash, then read the structure.
fn check_and_parse(bytes: &[u8], expected: &str) -> Result<Structure, Stop> {
    if sha256_hex(bytes) != expected {
        return Err(Stop::Permanent("hash_mismatch"));
    }
    parse(bytes, Limits::default()).map_err(|error| Stop::Permanent(error.code()))
}

/// The lowercase hex SHA-256 of `bytes`, the form stored with a copy.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        out.extend(char::from_digit(u32::from(byte >> 4), 16));
        out.extend(char::from_digit(u32::from(byte & 15), 16));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_lowercase_hex_of_the_known_empty_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_wrong_hash_is_permanent_and_checked_before_parsing() {
        let result = check_and_parse(b"not a zip", &"0".repeat(64));
        assert_eq!(result, Err(Stop::Permanent("hash_mismatch")));
    }

    #[test]
    fn a_right_hash_on_garbage_is_a_parse_failure_with_the_typed_code() {
        let bytes = b"not a zip";
        let sha = sha256_hex(bytes);
        assert_eq!(
            check_and_parse(bytes, &sha),
            Err(Stop::Permanent("not_an_epub"))
        );
    }
}
