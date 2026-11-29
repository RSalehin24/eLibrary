-- Kindle deliveries pulled from catalog's `kindle.requested` events. Like the mail outbox, a row
-- holds references only: the address is read from identity when the mail is sent and only a
-- masked form reaches the delivery log. `id` is catalog's request id, so one request is one
-- delivery (claim before send) and catalog's report and our status route use the same id.

create table kindle_deliveries (
    id               uuid primary key,
    event_id         uuid        not null unique,
    user_id          uuid        not null,
    book_id          uuid        not null,
    version_id       uuid        not null,
    address_index    integer     not null check (address_index >= 0),
    state            text        not null check (state in ('queued', 'sending', 'sent', 'rejected', 'failed')),
    reason           text        check (reason in ('unsupported_format', 'too_large', 'no_address',
                                                   'sender_not_approved', 'smtp_failed')),
    error_class      text        check (error_class in ('retryable', 'permanent')),
    size_bytes       bigint      check (size_bytes >= 0),
    attempts         integer     not null default 0 check (attempts >= 0),
    next_attempt_at  timestamptz not null,
    lease_until      timestamptz,
    next_report_at   timestamptz not null,
    reported_at      timestamptz,
    created_at       timestamptz not null,
    updated_at       timestamptz not null
);
create index kindle_due on kindle_deliveries (next_attempt_at) where state in ('queued', 'sending');
create index kindle_unreported on kindle_deliveries (next_report_at)
    where state in ('sent', 'rejected', 'failed') and reported_at is null;
create index kindle_by_user on kindle_deliveries (user_id, created_at);

-- The delivery log covers both kinds: one row per attempt, for a mail or for a Kindle delivery.
alter table delivery_log alter column outbox_id drop not null;
alter table delivery_log add column kindle_id uuid references kindle_deliveries (id) on delete cascade;
alter table delivery_log add column reason text
    check (reason in ('unsupported_format', 'too_large', 'no_address', 'sender_not_approved', 'smtp_failed'));
alter table delivery_log add constraint delivery_log_one_subject
    check ((outbox_id is null) <> (kindle_id is null));
alter table delivery_log drop constraint delivery_log_status_check;
alter table delivery_log add constraint delivery_log_status_check
    check (status in ('sent', 'retry', 'failed', 'rejected'));
create index delivery_log_by_kindle on delivery_log (kindle_id, attempt);
