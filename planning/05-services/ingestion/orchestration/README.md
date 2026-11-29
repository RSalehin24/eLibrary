# Orchestration - job queue, leases, scheduling, publish hand-off

Status: DRAFT (PostgreSQL job queue, ADR-0021; requirements REQ-ING-004, 005, 006, 007, 029, 033, 034)

How work runs. No saga framework, no Redis, no broker, no work inside an HTTP request. Tables: [domain model](../domain-model.md). Transitions and guards: [state machines](../state-machines.md). This page is the operating summary and the failure table.

## Containers

`ingestion-api` serves HTTP and SSE and only inserts rows. `ingestion-worker` (same image, command `worker`) runs the claimer, the executors, the reaper, the scheduler tick, the catalog event consumer and the retention job. Both mount the secret cookie file read-only.

## Job queue

- A job is a row in `jobs`; the next job of a request is inserted in the same transaction as the previous job's success (scrape, curate, duplicate_check, build, publish). Other kinds: `sync`, `check_credential`, `scheduler_tick`, `retention`.
- Claim: `UPDATE ... WHERE id = (SELECT ... WHERE state='queued' AND run_after <= now() ORDER BY priority DESC, run_after, id FOR UPDATE SKIP LOCKED LIMIT 1)` sets `running`, `lease_epoch + 1`, `lease_expires_at = now() + 120 s` (provisional) and `attempt + 1`.
- Lease: the working thread extends it between pages and at step boundaries; a hung thread cannot keep a lease alive. Every executor write carries `AND lease_epoch = $epoch`; a zombie's writes touch zero rows and it stops.
- Reaper (worker, every 30 s, idempotent): `running` with an expired lease goes back to `queued` (attempt below max) or `failed` (`lease_expired`). It is the only time-driven transition.
- Idempotency: each step is safe to run twice; outputs are keyed by input hashes (page URL key, `(request_id, version_no)`, `build_hash`), and `jobs.idempotency_key` is unique. Steps write new output before replacing old.
- Concurrency: worker slots from settings (scrape default 2, one in-flight request per source host) with the page delay; priority manual > reprocess > sync > scheduled recheck.

## Typed errors

Executors return a typed error; the queue decides only from the class, never from message text (table in [domain model](../domain-model.md) section 3). `retryable` and `rate_limited` re-queue with a delay (no sleeping worker); `auth_required` parks the request in `awaiting_credential`; `permanent` fails the job and moves the request to `needs_review` (with the matching review item) or `failed`. A job `succeeded` only means the step ran; the request carries status and outcome, so a failed build can never be reported as success.

## Cancel

The API sets `cancel_requested` on the request and its job. A `queued` job is cancelled at once. A running executor reads the flag before every page and between steps, writes its cursor, and ends `cancelled`; one in-flight HTTP request cannot be interrupted (bounded by its timeout). Long jobs (catalog sync included) have page and error budgets and honour the flag. Cancelling a request that is `done`/`submitted` is refused: reject the version in catalog.

## Sync and automation scheduling

- `scheduler_tick` (one job, every 60 s, claimed like any job) finds due `automation_settings` rows under `FOR UPDATE SKIP LOCKED`, inserts the `sync_runs` row and its `sync` job and moves `next_due_at` to the next slot in the same transaction, so a failure never causes a retry loop and a slot missed during downtime runs once. Exact sequence: [state machines](../state-machines.md) section 5.
- The `sync` job pages through the source listing (bounded, checkpointed per page), upserts `mirror_entries`, reconciles only when `listing_ok`, and, for automation, creates requests in batches of at most 50 bounded by `max_requests_per_run` (default 50) and `max_open_requests`. It never fetches book bodies.
- The incomplete-book recheck is the same sequence with kind `incomplete`. Automation is off by default.

## Publish hand-off to catalog

1. `publish` runs only when `build_artifacts.state = 'built'` (the audit passed).
2. `POST catalog /internal/books/{book_id}/versions` (metadata, EPUB, cover, preview) with `Idempotency-Key = build_hash` and the internal service token. A replay returns the same version (README OPEN-5: ingestion chooses `book_id`).
3. 200/201 sets the artifact `sent`, stores `version_id` and sets the request `done` / `published` (the version is already visible; no human step, D-49). A 5xx or timeout is retryable; a 4xx is permanent (`catalog_rejected`, review item).
4. Catalog publishes the version in the same call (no approval, D-49). Ingestion pulls catalog events (`GET /internal/events?after=<cursor>`, cursor in `event_cursors`, idempotent by `version_id`), and also resyncs through `GET /internal/books` if the cursor is lost. `book.published` sets the artifact `accepted` (confirmation). A build with any failed gate never reaches catalog and nothing is visible to readers (INV-ING-036).
5. The files of the previous published version are kept until the next version is published.

## Review and reprocessing

- Review inbox: `review_items` by kind with evidence and typed resolution actions; `duplicate_reviews` are separate. A resolution is stored as an override input and replayed by every later run, so a reprocess never undoes a curator decision.
- Reprocess: run curate and duplicate_check on the stored scrape cache with a chosen ruleset version without publishing, show a structured diff (sections, entities, text), and only on explicit apply run build and publish as a new version. The previous published version stays until the new one is published. Re-anchoring annotations is a reader concern.

## Retention job

Daily `retention` job (idempotent): raw scraped pages at 30 days, files of terminal requests, expired `job_log` and `events` rows, superseded candidate files. It never touches files of the currently published version or the previous version before the next one is published ([domain model](../domain-model.md) section 11).

## Failure handling

| Failure | Handling |
|---|---|
| Source 5xx or timeouts | retryable with back-off; after the attempts the request is `needs_review` (`IncompleteSource`), not silently failed |
| Source outage or bot block that persists | no evasion; the operator is shown the cause (credential status, `source_changed`, block page) |
| 401/403/login page, expired cookie | `auth_required`; `awaiting_credential`; the credential status is shown on every console screen |
| Parse yields zero blocks | `needs_review` (`ConservationFailure` or `LockedSource`) |
| Validator invariant false | `needs_review (ConservationFailure)`; `invariant_violation` metric |
| Build audit fails | artifact `audit_failed`, `needs_review (BuildFailed)`; retry allowed; nothing sent |
| Catalog unavailable | retryable; idempotent publish; no duplicate version |
| Worker kill | lease expiry requeues; outputs recomputed or reused by key |
| Source layout changed | `SourceDrift` review; new scrape jobs of that adapter held until the canary passes |

## Observability

Structured logs carry the job correlation id; per job: step timings, block counts per stage, ledger summary, review counts; per ruleset: gold metrics. Queue depth, oldest queued age, lease-expiry count, credential status and drift state are exported. The console receives `request.changed` and `job.progress` through SSE; GET endpoints remain the record.

## As built (`crates/svc-ingestion`, 2026-11-29)

Migration 0002 creates `requests` (all columns of domain model section 2; `mirror_entry_id` has no foreign key until `mirror_entries` exists; the partial unique index allows one active request per `url_key`; checks for mirror-iff-entry and published-has-version), `jobs` (section 3; `idempotency_key` unique; partial unique `request_id` over queued and running; checks: a lease exists exactly while `running`, `attempt <= max_attempts`, a finish time exactly for the three final states) and `job_log`. Migration 0004 adds `request_attempts` (one row per run of a request's job: `running`, `succeeded`, `failed`, `requeued`, `cancelled` or `lost`, with the error class and code). Migration 0003 adds `audit_log` (insert-only by a trigger; deleting rows older than a year is allowed), the console `events` outbox (`request.changed`; `pg_notify('ingestion_events')` after each insert; inserts take an advisory lock until commit so ids become visible in order) and `requests.discarded` (I-41). Not yet: `mirror_entries`.

`retry.rs` (pure): `ErrorClass` (`Retryable`, `RateLimited`, `AuthRequired`, `Permanent`) and `decide(class, (attempt, max_attempts), (retry_after, jitter)) -> Next::{Requeue(wait), Fail}`: authentication and permanent errors fail at once, exhausted attempts fail, retryable waits `30 s * 2^attempt` (capped, plus the caller's jitter), rate-limited waits the source's `Retry-After` (default 60 s, capped at 1 h) and counts as an attempt. My choices, not in the plan: the 6 h back-off cap, the 1 h `Retry-After` cap, the 60 s default.

`queue.rs`: `enqueue(conn, now, NewJob)` (an equal idempotency key returns `Existing`; a second active job for a request is `QueueError::RequestBusy`), `claim(pool, ClaimRequest {worker, now, lease})` (the statement of section 3 plus `attempt < max_attempts`; `FOR UPDATE SKIP LOCKED`, priority then `run_after`), `Hold {id, epoch}` for fenced writes, `heartbeat(conn, hold, Beat {now, until, cursor})` (`false` when stale), `complete` (`Applied`, `AlreadyDone` for the same epoch, `Stale`), `fail(conn, hold, Failure {error: JobError, now})` (`Requeued {run_after}`, `Ended`, `Stale`), `cancel` (queued: at once; running: flag), `cancel_requested`, `acknowledge_cancel`, and `reap(conn, now)` (one statement: expired leases go back to `queued` or to `failed` with code `lease_expired`, class permanent). Time is always passed in. The functions take a connection so the caller can commit a step's `complete` and the next `enqueue` in one transaction. 13 database tests (`tests/queue.rs`: idempotent enqueue, one active job per request, claim order and future jobs skipped, 8 concurrent claims over 3 jobs give each to one worker, heartbeat and cursor with a stale epoch refused, completion idempotence, back-off times, permanent and auth failures, rate limit wait, reaper requeue and fail, zombie fenced after a new claim, cancel, lease check constraint) and 4 unit tests. Not built: the worker loop that claims, heartbeats and runs executors, the reaper timer, `job_log` writes, lease-length and slot settings, per-host concurrency, the `retry` operator action, the property tests of TST-ING-005 (the formal model `JobLifecycle.tla` is not yet checked against these statements).

### Request transitions as built (2026-11-29)

`transition.rs` (pure): `Status`, `Outcome`, `Event` (18 events: `claimed`, `retry_later`, `step_done`, `auth_required`, `credential_restored`, `needs_review`, `failed`, `built`, `published`, `catalog_rejected`, `review_resolved`, `confirm_duplicate`, `create_new`, `cancel_requested`, `cancel_honored`, `retry`, `reprocess`, `discard`) and one rule table that is state machines section 1 row by row; `next(snapshot, event)` gives the new status, outcome and cancel flag or nothing, `allowed(snapshot)` names the events a 409 `invalid_transition` lists. `cancel_requested` on a running request only sets the flag (the status and an outcome `built` stay); `cancel_honored` ends it `cancelled`. Retry and reprocess clear the outcome and the flag; a discarded request allows nothing but a repeated `discard`.

`requests.rs`: `create` (the request `queued` at step `scrape`, its first `scrape` job with key `scrape:<request id>:1`, an `audit_log` row and a `request.changed` event, in the caller's transaction; a second active request for the URL is `ActiveRequestExists` and writes nothing) and `apply(conn, Change {revision {id, state_version}, event, stamp {actor, now}, job_id, step, error, version_id})`: locks the row `for update`, compares `state_version` (`Stale`), checks the table (`NotAllowed` with `allowed`), updates (the version goes up by one; a retry whose URL another active request took gives `ActiveRequestExists`), then writes the audit row (`request.<event>`, the job id, from and to) and the event. The events that finish a step clear the stored error; `Published` needs `version_id` (the table's check). 9 unit tests and 10 database tests (`tests/requests.rs`: create writes job, audit and event; a busy URL writes nothing; the pipeline to published logs six audit rows and six events; a stale version and an illegal event change nothing; published without a version leaves no trace; a rollback leaves neither audit nor event; retry refused when the URL is taken; a discarded request cannot be retried; two writers with one version give one winner; the audit log refuses update and delete). Not built: `request_attempts`, the HTTP routes, the review items.

### Jobs and requests together as built (2026-11-29)

`steps.rs` joins the queue and the request machine; every function runs in the caller's transaction, so job row, request row, audit row, event row and the next job commit together. `start` (after `claim`: a `queued` request becomes `running`; a `running` one, as for the publish job after a build, stays; any other status means the request was cancelled or finished meanwhile, so the job is `abandon`ed, ended `cancelled`, and `Started::Abandoned` comes back), `succeed(Settle {job, actor, now}, Finish {advance, next_job})` (`Advance::Next(kind)` is `step_done` and inserts the next job; `Built` keeps the request `running` with outcome `built` and inserts `publish`; `Published {version_id}`, `NeedsReview` and `CatalogRejected` insert nothing; the next job's idempotency key is `<kind>:<request>:v<state_version after the change>`, so a replay finds it; a repeat for the same lease epoch is `AlreadyDone` and changes nothing; a stale hold writes nothing), `fail_run` (the queue decides requeue or end by class; the request follows with `retry_later`, `auth_required` or `failed` and keeps the error class and code), `honor_cancel` (job and request `cancelled`) and `reap_expired` (the reaper, then each touched job's request: `retry_later` or `failed` with `lease_expired`; a request that does not allow it is listed in `skipped` and left alone). `queue::claim` now takes any executor, so a claim and `start` share a transaction; `queue::reap` returns the touched jobs. 9 database tests in `tests/steps.rs` (whole pipeline to published; repeat success; rolled-back success; retryable failures to the limit; rate limit leaves the request queued; auth required parks it; a zombie after the reaper writes nothing; the reaper failing a request; cancel flag ending both; cancel before the start abandoning the job). Not built: the worker loop itself (claim, run the executor with heartbeats, settle; the reaper timer), `request_attempts`, per-host concurrency and slots, the executors.

### Worker as built (2026-11-29)

`worker.rs`: `Worker {pool, name, lease, clock, ids, executors: HashMap<Kind, Arc<dyn Executor>>}`; `Executor::run(&Job, &Context) -> Running` (a boxed std future, no new crate) returns an `Outcome` (`Finished(Advance)`, `Failed(JobError)` or `Cancelled`); the `Context` gives `heartbeat(cursor)` (`false` when the hold is stale: stop) and `cancel_requested()`. `work_once(&worker)`: transaction 1 claims, starts the request (`steps::start`) and opens the attempt row; the executor runs outside any transaction; transaction 2 settles job, request and attempt together (`succeed`, `fail_run` or `honor_cancel`, then `attempts::close`; a stale hold changes nothing). A kind with no executor fails permanently with `no_executor`. `reap_once(&worker)` runs the reaper, moves the requests and marks the open attempts of the reaped jobs `lost` (`lease_expired`). They are free functions because this project's clippy allows one nested block, which a method in an `impl` already uses. `attempts.rs`: `open`, `close`, `lose`. 6 database tests in `tests/worker.rs` (idle queue; finished step settles all three rows; no executor; retryable failure recorded `requeued`; the flag cancels job and request; a dead worker's lease reaped and its attempt `lost`). Not built: the loop that calls `work_once` and `reap_once` on a timer with slots and the polite delay, shutdown, wiring into the `svc-ingestion-worker` binary (left out on purpose: with no executors every job would fail `no_executor`), a panicking executor (it loses its lease and the reaper takes the job back), per-host concurrency, the executors.

`runner.rs` (the timer loop, same day): `Pace {idle_pause 1 s, reap_every 30 s, jobs_per_round 5}` (my choices except the 30 s of the reaper), `run_jobs(worker, limit)` (jobs back to back until none is due or the limit is reached), `run_reaper`, `reap_due(last, now, every)` (pure) and `run(worker, pace)`, which never returns; failures are logged by class and the next round tries again. The `svc-ingestion-worker` binary now starts this loop through `database_routes` (a worker without a name or with a zero lease stops startup; the name is `ingestion-worker-<pid>`, the lease 120 s, ids are UUIDv7) with **no executors registered**: until the first executor and the API exist nothing creates jobs, and a job of any kind would end `failed` with `no_executor`. `svc-ingestion` gained `tracing`, `platform-random` and the tokio `time` feature (all approved for ingestion). One more database test (`run_jobs` limit) and one unit test (`reap_due`).
