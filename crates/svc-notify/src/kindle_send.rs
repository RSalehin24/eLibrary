//! Sends due Kindle deliveries (REQ-NTF-005..009). A row is claimed with a lease; the checks run
//! in the documented order: catalog's book facts, identity's Allow for `kindle`, the user's
//! address, our sender approval, then the EPUB from catalog, its format and the size of the
//! finished mail. Only then is the mail sent. Deliveries are handled one at a time, so at most
//! one attachment is in memory (INV-NTF-007). The result and one delivery-log row are written in
//! one transaction; the real address lives only in memory, the log keeps a masked form.

use platform_time::Instant;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::kindle_mail::{Parts, render};
use crate::kindle_peers::{Down, Peers, Verdict};
use crate::preflight::{Reason, address_at, check_file, sender_approved};
use crate::retry::{Step, next_step};
use crate::sender::{class_name, mask, millis};
use crate::transport::{MailTransport, SendError};

const BATCH: i64 = 5;

/// What the Kindle sender needs.
pub struct Deps<'a, T: MailTransport> {
    pub pool: &'a PgPool,
    pub peers: Peers<'a>,
    pub transport: &'a T,
    /// Whether the owner confirmed our sender on the Amazon approved list.
    pub sender_approved: bool,
}

/// One claimed delivery.
struct Claimed {
    id: Uuid,
    user_id: Uuid,
    book_id: Uuid,
    version_id: Uuid,
    address_index: i32,
    attempts: i32,
}

/// Why a delivery did not go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Refused for good; the reason is typed when the contract has one.
    Reject(Option<Reason>),
    /// A peer was unavailable: back to the retry schedule.
    Transient,
    /// The relay refused or was unreachable; the class decides.
    Smtp(SendError),
}

/// Who gets the mail and how to word it.
struct Recipient {
    address: String,
    masked: String,
    language: String,
    slug: String,
}

/// The outcome of one attempt: the size sent, or why not, and the masked address when known.
struct Attempt {
    result: Result<i64, Stop>,
    masked: Option<String>,
}

/// What to write after an attempt.
struct Settle {
    id: Uuid,
    attempt: i32,
    state: &'static str,
    status: &'static str,
    reason: Option<&'static str>,
    class: Option<&'static str>,
    masked: Option<String>,
    size: Option<i64>,
    next_ms: i64,
    at_ms: i64,
}

/// Claims up to five due deliveries and handles each. Returns how many were handled.
///
/// # Errors
/// A database error from the claim or a result write; rows left in `sending` are claimed again
/// when their lease expires.
pub async fn send_due<T: MailTransport>(
    deps: &Deps<'_, T>,
    now: Instant,
) -> Result<usize, sqlx::Error> {
    let rows = claim(deps.pool, now).await?;
    for row in &rows {
        let attempt = attempt(deps, now, row).await;
        write(deps.pool, &settle_for(row, now, &attempt)).await?;
    }
    Ok(rows.len())
}

type Row = (Uuid, Uuid, Uuid, Uuid, i32, i32);

async fn claim(pool: &PgPool, now: Instant) -> Result<Vec<Claimed>, sqlx::Error> {
    let rows = sqlx::query_as::<_, Row>(
        "with t as (select to_timestamp($1::bigint / 1000.0) as now),
         due as (
             select d.id from kindle_deliveries d, t
             where (d.state = 'queued' and d.next_attempt_at <= t.now)
                or (d.state = 'sending' and d.lease_until < t.now)
             order by d.next_attempt_at
             limit $2
             for update of d skip locked)
         update kindle_deliveries d
            set state = 'sending', lease_until = t.now + interval '5 minutes', updated_at = t.now
           from due, t
          where d.id = due.id
         returning d.id, d.user_id, d.book_id, d.version_id, d.address_index, d.attempts",
    )
    .bind(millis(now))
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(claimed).collect())
}

fn claimed((id, user_id, book_id, version_id, address_index, attempts): Row) -> Claimed {
    Claimed {
        id,
        user_id,
        book_id,
        version_id,
        address_index,
        attempts,
    }
}

async fn attempt<T: MailTransport>(deps: &Deps<'_, T>, now: Instant, row: &Claimed) -> Attempt {
    let who = match recipient(deps, now, row).await {
        Ok(who) => who,
        Err(stop) => {
            return Attempt {
                result: Err(stop),
                masked: None,
            };
        }
    };
    let masked = Some(who.masked.clone());
    let result = deliver(deps, now, (row, who)).await;
    Attempt { result, masked }
}

fn unavailable(_: Down) -> Stop {
    Stop::Transient
}

fn reject(reason: Reason) -> Stop {
    Stop::Reject(Some(reason))
}

/// Catalog's facts, identity's Allow and the user's address, in that order.
async fn recipient<T: MailTransport>(
    deps: &Deps<'_, T>,
    now: Instant,
    row: &Claimed,
) -> Result<Recipient, Stop> {
    let peers = deps.peers;
    let facts = peers.book(row.book_id, now).await.map_err(unavailable)?;
    let facts = facts.ok_or(reject(Reason::UnsupportedFormat))?;
    let verdict = peers
        .verdict((row.user_id, row.book_id), (&facts, now))
        .await
        .map_err(unavailable)?;
    refuse_denied(&verdict)?;
    let user = peers.user(row.user_id, now).await.map_err(unavailable)?;
    let user = user.ok_or(reject(Reason::NoAddress))?;
    let address = address_at(&user.kindle_addresses, row.address_index).map_err(reject)?;
    Ok(Recipient {
        masked: mask(address),
        address: address.to_owned(),
        language: user.language,
        slug: facts.slug,
    })
}

/// A deny is final; one about the book is the typed `unsupported_format`.
fn refuse_denied(verdict: &Verdict) -> Result<(), Stop> {
    match verdict {
        Verdict::Allow => Ok(()),
        Verdict::Deny(reason) if reason == "book_not_published" || reason == "book_deleted" => {
            Err(reject(Reason::UnsupportedFormat))
        }
        Verdict::Deny(_) => Err(Stop::Reject(None)),
    }
}

/// Approval, the file, its checks and the send; returns the size of the file sent.
async fn deliver<T: MailTransport>(
    deps: &Deps<'_, T>,
    now: Instant,
    (row, who): (&Claimed, Recipient),
) -> Result<i64, Stop> {
    sender_approved(deps.sender_approved).map_err(reject)?;
    let found = deps
        .peers
        .epub((row.book_id, row.version_id), now)
        .await
        .map_err(unavailable)?;
    let epub = found.ok_or(reject(Reason::UnsupportedFormat))?;
    check_file(&epub).map_err(reject)?;
    let size = i64::try_from(epub.len()).unwrap_or(i64::MAX);
    let parts = Parts {
        to: &who.address,
        language: &who.language,
        slug: &who.slug,
    };
    let mail = render(&parts, epub).ok_or(Stop::Reject(None))?;
    deps.transport.send_kindle(mail).await.map_err(Stop::Smtp)?;
    Ok(size)
}

fn settle_for(row: &Claimed, now: Instant, attempt: &Attempt) -> Settle {
    let at_ms = millis(now);
    let base = Settle {
        id: row.id,
        attempt: row.attempts.saturating_add(1),
        state: "sent",
        status: "sent",
        reason: None,
        class: None,
        masked: attempt.masked.clone(),
        size: None,
        next_ms: at_ms,
        at_ms,
    };
    match attempt.result {
        Ok(size) => Settle {
            size: Some(size),
            ..base
        },
        Err(Stop::Reject(reason)) => Settle {
            state: "rejected",
            status: "rejected",
            reason: reason.map(Reason::as_str),
            class: Some("permanent"),
            ..base
        },
        Err(Stop::Transient) => retry_or_fail(base, now, (SendError::Retryable, None)),
        Err(Stop::Smtp(error)) => retry_or_fail(base, now, (error, Some(Reason::SmtpFailed))),
    }
}

fn retry_or_fail(
    base: Settle,
    now: Instant,
    (error, reason): (SendError, Option<Reason>),
) -> Settle {
    let reason = reason.map(Reason::as_str);
    match next_step(base.attempt, error) {
        Step::RetryAfter(delay) => Settle {
            state: "queued",
            status: "retry",
            reason,
            class: Some("retryable"),
            next_ms: millis(now.checked_add(delay).unwrap_or(now)),
            ..base
        },
        Step::Fail => Settle {
            state: "failed",
            status: "failed",
            reason,
            class: Some(class_name(error)),
            ..base
        },
    }
}

async fn write(pool: &PgPool, settle: &Settle) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    update_row(&mut tx, settle).await?;
    log_attempt(&mut tx, settle).await?;
    tx.commit().await
}

async fn update_row(tx: &mut PgConnection, settle: &Settle) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update kindle_deliveries
            set state = $2, attempts = $3, reason = $4, error_class = $5, size_bytes = $6,
                next_attempt_at = to_timestamp($7::bigint / 1000.0), lease_until = null,
                next_report_at = to_timestamp($8::bigint / 1000.0),
                updated_at = to_timestamp($8::bigint / 1000.0)
          where id = $1",
    )
    .bind(settle.id)
    .bind(settle.state)
    .bind(settle.attempt)
    .bind(settle.reason)
    .bind(settle.class)
    .bind(settle.size)
    .bind(settle.next_ms)
    .bind(settle.at_ms)
    .execute(tx)
    .await
    .map(drop)
}

async fn log_attempt(tx: &mut PgConnection, settle: &Settle) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into delivery_log (kindle_id, attempt, status, error_class, reason, masked_address, at)
         values ($1, $2, $3, $4, $5, $6, to_timestamp($7::bigint / 1000.0))",
    )
    .bind(settle.id)
    .bind(settle.attempt)
    .bind(settle.status)
    .bind(settle.class)
    .bind(settle.reason)
    .bind(&settle.masked)
    .bind(settle.at_ms)
    .execute(tx)
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(attempts: i32) -> Claimed {
        Claimed {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            book_id: Uuid::nil(),
            version_id: Uuid::nil(),
            address_index: 0,
            attempts,
        }
    }

    fn settle(attempts: i32, result: Result<i64, Stop>) -> Option<Settle> {
        let now = Instant::from_unix_seconds(1_800_000_000)?;
        let attempt = Attempt {
            result,
            masked: Some("a***@x.org".to_owned()),
        };
        Some(settle_for(&row(attempts), now, &attempt))
    }

    fn shape(
        settle: Option<Settle>,
    ) -> Option<(&'static str, Option<&'static str>, Option<&'static str>)> {
        settle.map(|s| (s.state, s.reason, s.class))
    }

    #[test]
    fn success_is_sent_with_its_size() {
        let done = settle(0, Ok(7));
        assert_eq!(shape(done).map(|s| s.0), Some("sent"));
        assert_eq!(settle(0, Ok(7)).and_then(|s| s.size), Some(7));
    }

    #[test]
    fn a_refusal_is_rejected_once_with_its_reason() {
        let got = shape(settle(0, Err(Stop::Reject(Some(Reason::TooLarge)))));
        assert_eq!(
            got,
            Some(("rejected", Some("too_large"), Some("permanent")))
        );
        let denied = shape(settle(0, Err(Stop::Reject(None))));
        assert_eq!(denied, Some(("rejected", None, Some("permanent"))));
    }

    #[test]
    fn a_peer_outage_retries_then_fails_retryable_without_a_reason() {
        let first = shape(settle(0, Err(Stop::Transient)));
        assert_eq!(first, Some(("queued", None, Some("retryable"))));
        let last = shape(settle(5, Err(Stop::Transient)));
        assert_eq!(last, Some(("failed", None, Some("retryable"))));
    }

    #[test]
    fn relay_failures_follow_their_class() {
        let retry = shape(settle(1, Err(Stop::Smtp(SendError::Retryable))));
        assert_eq!(
            retry,
            Some(("queued", Some("smtp_failed"), Some("retryable")))
        );
        let exhausted = shape(settle(5, Err(Stop::Smtp(SendError::Retryable))));
        assert_eq!(
            exhausted,
            Some(("failed", Some("smtp_failed"), Some("retryable")))
        );
        let permanent = shape(settle(0, Err(Stop::Smtp(SendError::Permanent))));
        assert_eq!(
            permanent,
            Some(("failed", Some("smtp_failed"), Some("permanent")))
        );
    }

    #[test]
    fn only_book_denials_carry_the_format_reason() {
        let book = refuse_denied(&Verdict::Deny("book_deleted".to_owned()));
        assert_eq!(book, Err(Stop::Reject(Some(Reason::UnsupportedFormat))));
        let scope = refuse_denied(&Verdict::Deny("no_scope".to_owned()));
        assert_eq!(scope, Err(Stop::Reject(None)));
        assert_eq!(refuse_denied(&Verdict::Allow), Ok(()));
    }
}
