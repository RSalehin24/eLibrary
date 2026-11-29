-- Requests and the job queue (domain model sections 2 and 3). A request is one book build from
-- one source URL; status says where the work is, outcome says what happened to the book. A job
-- is one step of a request (or a standalone `sync`, `scheduler_tick`, ...), claimed with a lease
-- whose epoch fences every executor write.
--
-- Not here yet: `mirror_entries` (so `mirror_entry_id` has no foreign key), `request_attempts`,
-- `audit_log` and the console `events` outbox; they come with the request state machine.

create table requests (
    id                 uuid primary key,
    source_kind        text        not null check (source_kind in ('mirror', 'url')),
    mirror_entry_id    uuid,
    url_key            text        not null check (url_key <> ''),
    origin             text        not null check (origin in ('operator', 'automation')),
    requested_by       text        not null check (requested_by <> ''),
    status             text        not null
                       check (status in ('queued', 'running', 'awaiting_credential', 'needs_review',
                                         'done', 'failed', 'cancelled')),
    outcome            text        check (outcome in ('built', 'needs_review', 'duplicate', 'failed', 'published')),
    step               text        check (step in ('scrape', 'curate', 'duplicate_check', 'build', 'publish')),
    intent             text        not null check (intent in ('create', 'refresh_existing', 'new_edition')),
    parent_request_id  uuid references requests (id),
    edition_label      text,
    target_book_id     uuid,
    book_id            uuid        not null,
    version_id         uuid,
    forced             boolean     not null default false,
    forced_reason      text,
    cancel_requested   boolean     not null default false,
    last_error_class   text        check (last_error_class in ('retryable', 'rate_limited', 'auth_required', 'permanent')),
    last_error_code    text,
    created_at         timestamptz not null,
    updated_at         timestamptz not null,
    state_version      bigint      not null default 0,
    constraint requests_mirror_iff_entry check ((source_kind = 'mirror') = (mirror_entry_id is not null)),
    constraint requests_published_has_version check (outcome is distinct from 'published' or version_id is not null)
);

-- One active request per source URL.
create unique index requests_one_active_per_url on requests (url_key)
    where status in ('queued', 'running', 'awaiting_credential', 'needs_review');
create index requests_by_status on requests (status, updated_at);
create index requests_by_mirror_entry on requests (mirror_entry_id, created_at desc)
    where mirror_entry_id is not null;

create table jobs (
    id                uuid primary key,
    kind              text        not null
                      check (kind in ('scrape', 'curate', 'duplicate_check', 'build', 'publish', 'sync',
                                      'check_credential', 'scheduler_tick', 'retention')),
    request_id        uuid references requests (id),
    sync_run_id       uuid,
    state             text        not null check (state in ('queued', 'running', 'succeeded', 'failed', 'cancelled')),
    priority          smallint    not null default 0,
    run_after         timestamptz not null,
    attempt           integer     not null default 0 check (attempt >= 0),
    max_attempts      integer     not null default 3 check (max_attempts >= 1),
    lease_owner       text,
    lease_epoch       integer     not null default 0 check (lease_epoch >= 0),
    lease_expires_at  timestamptz,
    heartbeat_at      timestamptz,
    cancel_requested  boolean     not null default false,
    cursor            jsonb       not null default '{}'::jsonb,
    idempotency_key   text        not null unique check (idempotency_key <> ''),
    error_class       text        check (error_class in ('retryable', 'rate_limited', 'auth_required', 'permanent')),
    error_code        text,
    retry_after       timestamptz,
    created_at        timestamptz not null,
    started_at        timestamptz,
    finished_at       timestamptz,
    -- A job holds a lease exactly while it runs.
    constraint jobs_lease_iff_running check (
        (state = 'running') = (lease_owner is not null and lease_expires_at is not null)
    ),
    constraint jobs_attempt_within_max check (attempt <= max_attempts),
    constraint jobs_finished_has_time check (
        (state in ('succeeded', 'failed', 'cancelled')) = (finished_at is not null)
    )
);

-- At most one active job per request.
create unique index jobs_one_active_per_request on jobs (request_id)
    where request_id is not null and state in ('queued', 'running');
create index jobs_claim on jobs (priority desc, run_after) where state = 'queued';
create index jobs_reaper on jobs (lease_expires_at) where state = 'running';

create table job_log (
    job_id   uuid        not null references jobs (id) on delete cascade,
    at       timestamptz not null,
    level    text        not null check (level in ('debug', 'info', 'warn', 'error')),
    message  text        not null,
    fields   jsonb       not null default '{}'::jsonb
);
create index job_log_by_job on job_log (job_id, at);
