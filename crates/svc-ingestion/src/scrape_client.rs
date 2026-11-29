//! What the `scrape` job asks of the network, and how an answer is judged (acquisition README,
//! "Fetch policy" and "Retries"). The client is injected: it has one method, `get`, so there is
//! no way to send anything but a GET (INV-ING-010). The real HTTPS client waits on the TLS
//! connector decision (open-decisions Q-9); tests use a fake.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::queue::JobError;
use crate::retry::ErrorClass;

/// Largest page body read (acquisition README: 5 MiB per page).
pub const MAX_PAGE_BYTES: usize = 5 * 1024 * 1024;

/// What the source answered to one GET.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub status: u16,
    pub body: Vec<u8>,
    /// What the source asked for with `Retry-After`.
    pub retry_after: Option<Duration>,
}

/// A GET that got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Timeout,
    Network,
    /// The body passed [`MAX_PAGE_BYTES`].
    TooLarge,
    /// A redirect left the allowed hosts, looped, or went to a plain-HTTP address.
    RedirectRefused,
}

pub type Getting<'a> = Pin<Box<dyn Future<Output = Result<Fetched, Fault>> + Send + 'a>>;

/// GET only. `url` is the page's full address; the client sends the owner's credential only to
/// the allowed hosts and re-checks every redirect.
pub trait SourceClient: Send + Sync {
    fn get<'a>(&'a self, url: &'a str) -> Getting<'a>;
}

/// What a fetched page means for the job.
#[derive(Debug, Clone)]
pub enum Verdict {
    /// A page to read.
    Page,
    /// The source has no such page: for a chapter, the leaf is recorded `unreachable`.
    Gone,
    /// The job must stop or wait, with this typed error.
    Stop(JobError),
}

fn stop(class: ErrorClass, code: &str, retry_after: Option<Duration>) -> Verdict {
    Verdict::Stop(JobError {
        class,
        code: code.to_owned(),
        retry_after,
        jitter: Duration::ZERO,
    })
}

/// Judges a status code by class, never by text (retry table of the acquisition README): 200
/// is a page, 404 and 410 are gone, 401 and 403 need a new credential, 429 is the source asking
/// to slow down, 5xx is retryable, any other status is a permanent refusal.
#[must_use]
pub fn judge(fetched: &Fetched) -> Verdict {
    match fetched.status {
        200 => Verdict::Page,
        404 | 410 => Verdict::Gone,
        401 | 403 => stop(ErrorClass::AuthRequired, "credential_rejected", None),
        429 => stop(
            ErrorClass::RateLimited,
            "source_rate_limited",
            fetched.retry_after,
        ),
        500..=599 => stop(
            ErrorClass::Retryable,
            "source_unavailable",
            fetched.retry_after,
        ),
        _ => stop(ErrorClass::Permanent, "source_rejected", None),
    }
}

/// The typed error of a GET that got no answer.
#[must_use]
pub fn fault_error(fault: Fault) -> JobError {
    let (class, code) = match fault {
        Fault::Timeout => (ErrorClass::Retryable, "source_timeout"),
        Fault::Network => (ErrorClass::Retryable, "source_unreachable"),
        Fault::TooLarge => (ErrorClass::Permanent, "page_too_large"),
        Fault::RedirectRefused => (ErrorClass::Permanent, "redirect_refused"),
    };
    JobError {
        class,
        code: code.to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(status: u16, retry_after: Option<Duration>) -> Verdict {
        judge(&Fetched {
            status,
            body: Vec::new(),
            retry_after,
        })
    }

    fn class_of(verdict: &Verdict) -> Option<(ErrorClass, &str)> {
        match verdict {
            Verdict::Stop(error) => Some((error.class, error.code.as_str())),
            Verdict::Page | Verdict::Gone => None,
        }
    }

    #[test]
    fn statuses_are_judged_by_class() {
        assert!(matches!(at(200, None), Verdict::Page));
        assert!(matches!(at(404, None), Verdict::Gone));
        assert!(matches!(at(410, None), Verdict::Gone));
        assert_eq!(
            class_of(&at(401, None)),
            Some((ErrorClass::AuthRequired, "credential_rejected"))
        );
        assert_eq!(
            class_of(&at(403, None)),
            Some((ErrorClass::AuthRequired, "credential_rejected"))
        );
        assert_eq!(
            class_of(&at(503, None)),
            Some((ErrorClass::Retryable, "source_unavailable"))
        );
        assert_eq!(
            class_of(&at(418, None)),
            Some((ErrorClass::Permanent, "source_rejected"))
        );
        assert_eq!(
            class_of(&at(301, None)),
            Some((ErrorClass::Permanent, "source_rejected"))
        );
    }

    fn waits(verdict: &Verdict) -> Option<(ErrorClass, Option<Duration>)> {
        match verdict {
            Verdict::Stop(error) => Some((error.class, error.retry_after)),
            Verdict::Page | Verdict::Gone => None,
        }
    }

    #[test]
    fn a_429_carries_the_sources_retry_after() {
        let wait = Some(Duration::from_secs(30));
        assert_eq!(waits(&at(429, wait)), Some((ErrorClass::RateLimited, wait)));
    }

    #[test]
    fn faults_are_typed() {
        assert_eq!(fault_error(Fault::Timeout).class, ErrorClass::Retryable);
        assert_eq!(fault_error(Fault::Network).class, ErrorClass::Retryable);
        assert_eq!(fault_error(Fault::TooLarge).class, ErrorClass::Permanent);
        assert_eq!(fault_error(Fault::RedirectRefused).code, "redirect_refused");
    }
}
