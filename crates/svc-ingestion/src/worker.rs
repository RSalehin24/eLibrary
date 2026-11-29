//! The job worker (orchestration): claim a job and start its request in one transaction, run
//! its executor outside any transaction, then settle job, request and attempt in a second one.
//! Executors are plugged in by job kind. A worker that dies mid-run loses its lease and the
//! reaper takes the job back; a late settle by a zombie matches nothing (fencing).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use platform_time::Clock;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::attempts::{self, Closing, Ending};
use crate::queue::{Beat, ClaimRequest, Failed, Hold, Job, JobError, Kind, QueueError, Settled};
use crate::queue::{cancel_requested, claim, heartbeat};
use crate::requests::{RequestError, Stamp};
use crate::retry::ErrorClass;
use crate::steps::{
    Advance, Finish, ReapOutcome, Settle, Started, fail_run, honor_cancel, reap_expired, start,
    succeed,
};

/// What an executor reports.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The step ran; this is what it produced.
    Finished(Advance),
    /// The step failed with a typed error; the queue decides retry or end by its class.
    Failed(JobError),
    /// The step saw the cancel flag and stopped (its cursor is stored).
    Cancelled,
}

pub type Running<'a> = Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// What an executor may do while it runs: extend its lease and read the cancel flag.
pub struct Context {
    pool: PgPool,
    hold: Hold,
    lease: Duration,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl Context {
    /// Extends the lease and stores the cursor. `false` when the hold is stale: stop at once.
    ///
    /// # Errors
    /// On a database error.
    pub async fn heartbeat(&self, cursor: Option<serde_json::Value>) -> Result<bool, QueueError> {
        let now = self.clock.now();
        let until = now.checked_add(self.lease).unwrap_or(now);
        let mut conn = self.pool.acquire().await?;
        heartbeat(&mut conn, self.hold, Beat { now, until, cursor }).await
    }

    /// Whether the job was asked to cancel.
    ///
    /// # Errors
    /// On a database error.
    pub async fn cancel_requested(&self) -> Result<bool, QueueError> {
        let mut conn = self.pool.acquire().await?;
        cancel_requested(&mut conn, self.hold).await
    }
}

/// The code of one job kind.
pub trait Executor: Send + Sync {
    fn run<'a>(&'a self, job: &'a Job, context: &'a Context) -> Running<'a>;
}

/// What one `work_once` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Worked {
    /// No job was due.
    Idle,
    /// The job's request could not run; the job was cancelled.
    Abandoned,
    /// A job ran and was settled.
    Ran { kind: Kind, settled: Settled },
}

pub struct Worker {
    pub pool: PgPool,
    pub name: String,
    pub lease: Duration,
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// New ids for the jobs that follow a step.
    pub ids: Arc<dyn Fn() -> Uuid + Send + Sync>,
    pub executors: HashMap<Kind, Arc<dyn Executor>>,
}

/// Refuses a worker that could never run a job: no name to hold leases under, or a lease that
/// expires at once.
///
/// # Errors
/// With the reason, as text.
pub fn checked(worker: Worker) -> Result<Worker, &'static str> {
    match (worker.name.is_empty(), worker.lease.is_zero()) {
        (true, _) => Err("the worker needs a name"),
        (_, true) => Err("the lease must be longer than zero"),
        (false, false) => Ok(worker),
    }
}

const NO_EXECUTOR: &str = "no_executor";

fn missing() -> JobError {
    JobError {
        class: ErrorClass::Permanent,
        code: NO_EXECUTOR.to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    }
}

/// Claims the next due job, runs it, settles it.
///
/// # Errors
/// On a database error. A failed step is not an error here: it is settled by its class.
pub async fn work_once(worker: &Worker) -> Result<Worked, RequestError> {
    let Some((job, started)) = claim_and_start(worker).await? else {
        return Ok(Worked::Idle);
    };
    if started == Started::Abandoned {
        return Ok(Worked::Abandoned);
    }
    let outcome = execute(worker, &job).await;
    let settled = settle_run(worker, &job, outcome).await?;
    Ok(Worked::Ran {
        kind: job.kind,
        settled,
    })
}

async fn claim_and_start(worker: &Worker) -> Result<Option<(Job, Started)>, RequestError> {
    let now = worker.clock.now();
    let mut tx = worker.pool.begin().await?;
    let request = ClaimRequest {
        worker: &worker.name,
        now,
        lease: worker.lease,
    };
    let Some(job) = claim(&mut *tx, request).await? else {
        return Ok(None);
    };
    let settle = Settle {
        job: &job,
        actor: &worker.name,
        now,
    };
    let started = start(&mut tx, &settle).await?;
    attempts::open(&mut tx, &job, now).await?;
    tx.commit().await?;
    Ok(Some((job, started)))
}

async fn execute(worker: &Worker, job: &Job) -> Outcome {
    let Some(executor) = worker.executors.get(&job.kind) else {
        return Outcome::Failed(missing());
    };
    let context = Context {
        pool: worker.pool.clone(),
        hold: job.hold,
        lease: worker.lease,
        clock: Arc::clone(&worker.clock),
    };
    executor.run(job, &context).await
}

/// How a run was settled: the queue's answer and what the attempt row records.
struct Settled3 {
    settled: Settled,
    closing: Closing,
    error: Option<(ErrorClass, String)>,
}

fn done(settled: Settled, closing: Closing) -> Settled3 {
    Settled3 {
        settled,
        closing,
        error: None,
    }
}

async fn settle_failed(
    conn: &mut PgConnection,
    settle: &Settle<'_>,
    error: JobError,
) -> Result<Settled3, RequestError> {
    let reported = (error.class, error.code.clone());
    let result = fail_run(conn, settle, error).await?;
    Ok(Settled3 {
        settled: settled_of(result),
        closing: closing_of(result),
        error: Some(reported),
    })
}

async fn settle_outcome(
    conn: &mut PgConnection,
    (worker, job): (&Worker, &Job),
    outcome: Outcome,
) -> Result<Settled3, RequestError> {
    let settle = Settle {
        job,
        actor: &worker.name,
        now: worker.clock.now(),
    };
    match outcome {
        Outcome::Finished(advance) => {
            let next_job = (worker.ids)();
            let settled = succeed(conn, &settle, &Finish { advance, next_job }).await?;
            Ok(done(settled, Closing::Succeeded))
        }
        Outcome::Cancelled => {
            let settled = honor_cancel(conn, &settle).await?;
            Ok(done(settled, Closing::Cancelled))
        }
        Outcome::Failed(error) => settle_failed(conn, &settle, error).await,
    }
}

fn settled_of(result: Failed) -> Settled {
    match result {
        Failed::Stale => Settled::Stale,
        Failed::Requeued { .. } | Failed::Ended => Settled::Applied,
    }
}

fn closing_of(result: Failed) -> Closing {
    match result {
        Failed::Requeued { .. } => Closing::Requeued,
        Failed::Ended | Failed::Stale => Closing::Failed,
    }
}

async fn settle_run(worker: &Worker, job: &Job, outcome: Outcome) -> Result<Settled, RequestError> {
    let mut tx = worker.pool.begin().await?;
    let done = settle_outcome(&mut tx, (worker, job), outcome).await?;
    if done.settled == Settled::Applied {
        let error = done
            .error
            .as_ref()
            .map(|(class, code)| (*class, code.as_str()));
        let ending = Ending {
            closing: done.closing,
            error,
            now: worker.clock.now(),
        };
        attempts::close(&mut tx, job, ending).await?;
    }
    tx.commit().await?;
    Ok(done.settled)
}

/// Runs the reaper once: expired leases go back to the queue or end, with their requests.
///
/// # Errors
/// On a database error.
pub async fn reap_once(worker: &Worker) -> Result<ReapOutcome, RequestError> {
    let mut tx = worker.pool.begin().await?;
    let stamp = Stamp {
        actor: &worker.name,
        now: worker.clock.now(),
    };
    let outcome = reap_expired(&mut tx, stamp).await?;
    tx.commit().await?;
    Ok(outcome)
}
