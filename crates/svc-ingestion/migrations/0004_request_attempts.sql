-- One row per run of a job that belongs to a request (domain model section 2): bounded history
-- for retries, shown in the console. A run is `running` until the worker settles it or the
-- reaper marks it `lost`.

create table request_attempts (
    job_id       uuid        not null references jobs (id) on delete cascade,
    attempt_no   integer     not null check (attempt_no >= 1),
    request_id   uuid        not null references requests (id),
    started_at   timestamptz not null,
    finished_at  timestamptz,
    status       text        not null default 'running'
                 check (status in ('running', 'succeeded', 'failed', 'requeued', 'cancelled', 'lost')),
    error_class  text        check (error_class in ('retryable', 'rate_limited', 'auth_required', 'permanent')),
    error_code   text,
    primary key (job_id, attempt_no),
    constraint request_attempts_finished_iff_settled check ((status = 'running') = (finished_at is null))
);
create index request_attempts_by_request on request_attempts (request_id, started_at);
