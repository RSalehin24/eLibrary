//! What a failed job does next (domain model section 3, typed errors), pure: the decision uses
//! the error class, never message text. A worker never sleeps to back off; the job is queued
//! again with a later `run_after`.

use std::time::Duration;

/// The class an executor reports; a closed set (REQ-ING-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    Retryable,
    RateLimited,
    AuthRequired,
    Permanent,
}

impl ErrorClass {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retryable => "retryable",
            Self::RateLimited => "rate_limited",
            Self::AuthRequired => "auth_required",
            Self::Permanent => "permanent",
        }
    }
}

/// Base of the exponential back-off (provisional, domain model section 3).
pub const BACKOFF_BASE: Duration = Duration::from_secs(30);
/// The longest back-off (my choice, not in the plan).
pub const BACKOFF_CAP: Duration = Duration::from_hours(6);
/// The longest wait a source may ask for with `Retry-After` (my choice).
pub const RETRY_AFTER_CAP: Duration = Duration::from_hours(1);
/// The wait for a rate limit that named none (my choice).
pub const RATE_LIMIT_DEFAULT: Duration = Duration::from_mins(1);

/// What to do with the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Queue it again, not before this wait.
    Requeue(Duration),
    /// End it `failed`.
    Fail,
}

/// `base * 2^attempt` (attempt counted from 1 for the first failure), capped.
#[must_use]
pub fn backoff(attempt: i32) -> Duration {
    let doublings = u32::try_from(attempt.max(0)).unwrap_or(0).min(20);
    BACKOFF_BASE
        .checked_mul(1_u32 << doublings)
        .map_or(BACKOFF_CAP, |wait| wait.min(BACKOFF_CAP))
}

/// The next step after failed attempt `attempt` of `max_attempts`. `retry_after` is what the
/// source asked for and `jitter` is added to a back-off (never to a source's own wait).
/// Retryable and rate-limited errors count as attempts; authentication and permanent errors
/// fail the job at once.
#[must_use]
pub fn decide(
    class: ErrorClass,
    (attempt, max_attempts): (i32, i32),
    (retry_after, jitter): (Option<Duration>, Duration),
) -> Next {
    let exhausted = attempt >= max_attempts;
    match class {
        ErrorClass::AuthRequired | ErrorClass::Permanent => Next::Fail,
        _ if exhausted => Next::Fail,
        ErrorClass::Retryable => Next::Requeue(backoff(attempt) + jitter),
        ErrorClass::RateLimited => {
            let asked = retry_after.unwrap_or(RATE_LIMIT_DEFAULT);
            Next::Requeue(asked.min(RETRY_AFTER_CAP))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: (Option<Duration>, Duration) = (None, Duration::ZERO);

    #[test]
    fn backoff_doubles_from_the_base_and_is_capped() {
        let waits: Vec<u64> = [1, 2, 3, 4, 10, 40]
            .iter()
            .map(|n| backoff(*n).as_secs())
            .collect();
        assert_eq!(waits, [60, 120, 240, 480, 21_600, 21_600]);
    }

    #[test]
    fn permanent_and_auth_fail_at_once_whatever_the_attempts() {
        let classes = [ErrorClass::Permanent, ErrorClass::AuthRequired];
        assert!(
            classes
                .iter()
                .all(|class| decide(*class, (1, 3), NONE) == Next::Fail)
        );
    }

    #[test]
    fn retryable_requeues_until_the_attempts_are_used() {
        let jitter = Duration::from_secs(7);
        assert_eq!(
            decide(ErrorClass::Retryable, (1, 3), (None, jitter)),
            Next::Requeue(Duration::from_secs(67))
        );
        assert_eq!(decide(ErrorClass::Retryable, (3, 3), NONE), Next::Fail);
    }

    #[test]
    fn rate_limited_waits_as_asked_within_the_cap_and_counts_as_an_attempt() {
        let ask = |s| (Some(Duration::from_secs(s)), Duration::from_secs(9));
        assert_eq!(
            decide(ErrorClass::RateLimited, (1, 3), ask(120)),
            Next::Requeue(Duration::from_secs(120))
        );
        assert_eq!(
            decide(ErrorClass::RateLimited, (1, 3), ask(86_400)),
            Next::Requeue(RETRY_AFTER_CAP)
        );
        assert_eq!(
            decide(ErrorClass::RateLimited, (1, 3), NONE),
            Next::Requeue(RATE_LIMIT_DEFAULT)
        );
        assert_eq!(decide(ErrorClass::RateLimited, (3, 3), ask(1)), Next::Fail);
    }
}
