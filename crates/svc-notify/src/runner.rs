//! The background loop: pull new mail events from identity and Kindle requests from catalog, send
//! what is due and report finished Kindle deliveries to catalog. A failure in one step is logged
//! by class only and the next round tries again (REQ-NTF-001, 002, 008, 009).

use std::time::Duration;

use platform_internal_http::Caller;
use platform_time::{Clock, Instant, SystemClock};
use sqlx::PgPool;

use crate::kindle_peers::Peers;
use crate::kindle_report::{self, report_due};
use crate::kindle_send::{self, send_due as send_kindle_due};
use crate::puller::{Hub, Source, pull_all};
use crate::sender::{Deps, send_due};
use crate::transport::MailTransport;

const ROUND_PAUSE: Duration = Duration::from_secs(5);

/// Everything one notify instance needs to run its loop.
pub struct Loops<T: MailTransport> {
    pub pool: PgPool,
    pub caller: Caller,
    pub identity_base: String,
    pub catalog_base: String,
    /// The owner confirmed our sender on the Kindle approved list (REQ-NTF-006).
    pub sender_approved: bool,
    pub transport: T,
}

/// What one round did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Round {
    pub pulled: usize,
    pub handled: usize,
    pub kindle_pulled: usize,
    pub kindle_handled: usize,
    pub reported: usize,
}

/// One round: mail first, then Kindle; a failing step is logged and counts as zero.
pub async fn round<T: MailTransport>(loops: &Loops<T>) -> Round {
    let now = SystemClock.now();
    let (pulled, handled) = mail_step(loops, now).await;
    let (kindle_pulled, kindle_handled, reported) = kindle_step(loops, now).await;
    Round {
        pulled,
        handled,
        kindle_pulled,
        kindle_handled,
        reported,
    }
}

async fn mail_step<T: MailTransport>(loops: &Loops<T>, now: Instant) -> (usize, usize) {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
    };
    let source = Source {
        name: "identity",
        base: &loops.identity_base,
    };
    let pulled = pull_all(hub, source, now).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "pulling mail events failed");
        0
    });
    let deps = Deps {
        pool: &loops.pool,
        caller: &loops.caller,
        identity_base: &loops.identity_base,
        transport: &loops.transport,
    };
    let handled = send_due(&deps, now).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "sending mail failed");
        0
    });
    (pulled, handled)
}

async fn kindle_step<T: MailTransport>(loops: &Loops<T>, now: Instant) -> (usize, usize, usize) {
    let pulled = pull_requests(loops, now).await;
    let peers = Peers {
        caller: &loops.caller,
        identity: &loops.identity_base,
        catalog: &loops.catalog_base,
    };
    let handled = send_requests(loops, peers, now).await;
    let reporting = kindle_report::Deps {
        pool: &loops.pool,
        peers,
    };
    let reported = report_due(reporting, now).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "reporting kindle status failed");
        0
    });
    (pulled, handled, reported)
}

async fn pull_requests<T: MailTransport>(loops: &Loops<T>, now: Instant) -> usize {
    let hub = Hub {
        pool: &loops.pool,
        caller: &loops.caller,
    };
    let source = Source {
        name: "catalog",
        base: &loops.catalog_base,
    };
    pull_all(hub, source, now).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "pulling kindle requests failed");
        0
    })
}

async fn send_requests<T: MailTransport>(
    loops: &Loops<T>,
    peers: Peers<'_>,
    now: Instant,
) -> usize {
    let deps = kindle_send::Deps {
        pool: &loops.pool,
        peers,
        transport: &loops.transport,
        sender_approved: loops.sender_approved,
    };
    send_kindle_due(&deps, now).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "sending kindle mail failed");
        0
    })
}

/// Runs rounds for as long as the process lives.
pub async fn run<T: MailTransport>(loops: Loops<T>) {
    loop {
        round(&loops).await;
        tokio::time::sleep(ROUND_PAUSE).await;
    }
}
