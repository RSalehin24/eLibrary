//! The worker's timer loop: run due jobs one after the other (at most a few per round), run the
//! reaper on its own period, then sleep when nothing is due. A failure is logged by class and
//! the next round tries again.

use std::time::Duration;

use platform_time::Instant;

use crate::worker::{Worked, Worker, reap_once, work_once};

/// How often the loop does what.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// The sleep after a round that found no job.
    pub idle_pause: Duration,
    /// The reaper's period (state machines section 3: every 30 s).
    pub reap_every: Duration,
    /// Jobs run back to back before the reaper and the sleep get their turn.
    pub jobs_per_round: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            idle_pause: Duration::from_secs(1),
            reap_every: Duration::from_secs(30),
            jobs_per_round: 5,
        }
    }
}

/// Whether the reaper is due: never ran, or its period has passed.
#[must_use]
pub fn reap_due(last: Option<Instant>, now: Instant, every: Duration) -> bool {
    last.is_none_or(|at| at.checked_add(every).is_none_or(|due| due <= now))
}

/// Runs jobs until none is due or the round's limit is reached; returns how many ran.
pub async fn run_jobs(worker: &Worker, limit: usize) -> usize {
    let mut ran = 0;
    while ran < limit && run_one(worker).await {
        ran += 1;
    }
    ran
}

/// Runs one job; false when there was none or the database failed.
async fn run_one(worker: &Worker) -> bool {
    match work_once(worker).await {
        Ok(Worked::Idle) => false,
        Ok(done) => {
            tracing::info!(worked = ?done, "job settled");
            true
        }
        Err(error) => {
            tracing::warn!(error = %error, "job could not be recorded");
            false
        }
    }
}

/// Runs the reaper and logs what it did.
pub async fn run_reaper(worker: &Worker) {
    match reap_once(worker).await {
        Ok(done) if done.reaped.jobs.is_empty() => {}
        Ok(done) => {
            tracing::warn!(
                requeued = done.reaped.requeued,
                failed = done.reaped.failed,
                skipped = done.skipped.len(),
                "expired leases reaped"
            );
        }
        Err(error) => tracing::warn!(error = %error, "reaper failed"),
    }
}

/// Runs the reaper when it is due; gives the time of its latest run.
async fn reap_if_due(worker: &Worker, last: Option<Instant>, every: Duration) -> Option<Instant> {
    let now = worker.clock.now();
    if !reap_due(last, now, every) {
        return last;
    }
    run_reaper(worker).await;
    Some(now)
}

async fn rest_if_idle(ran: usize, pause: Duration) {
    if ran == 0 {
        tokio::time::sleep(pause).await;
    }
}

/// The loop; never returns.
pub async fn run(worker: Worker, pace: Pace) {
    let mut last_reap = None;
    loop {
        let ran = run_jobs(&worker, pace.jobs_per_round).await;
        last_reap = reap_if_due(&worker, last_reap, pace.reap_every).await;
        rest_if_idle(ran, pace.idle_pause).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Instant {
        Instant::from_unix_seconds(1_800_000_000 + seconds).unwrap_or_else(|| at(0))
    }

    #[test]
    fn the_reaper_is_due_at_start_and_after_its_period() {
        let every = Duration::from_secs(30);
        assert!(reap_due(None, at(0), every));
        assert!(!reap_due(Some(at(0)), at(29), every));
        assert!(reap_due(Some(at(0)), at(30), every));
    }
}
