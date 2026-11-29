-- Title keys for duplicate matching (`POST /internal/books/match`) and the Kindle requests whose
-- status notify reports back (`POST /internal/kindle-requests/{id}/status`, INV-CAT-029).

-- The keys are computed by the shared normalizer at publish (domain-text, ingestion domain model
-- section 9). why: no default; catalog starts empty (D-32), and a database holding versions from
-- before this migration must be recreated rather than carry versions that matching cannot see.
alter table book_versions
    add column title_exact_key text    not null check (title_exact_key <> ''),
    add column title_loose_key text    not null check (title_loose_key <> ''),
    add column key_version     integer not null check (key_version > 0);
create index book_versions_by_title_exact_key on book_versions (title_exact_key);
create index book_versions_by_title_loose_key on book_versions (title_loose_key);

create table kindle_requests (
    id              uuid primary key,
    user_id         uuid        not null,
    book_id         uuid        not null references books (id),
    version_id      uuid        not null references book_versions (id),
    -- identity keeps at most 5 addresses, numbered from 0 (`kindle_addresses.position`).
    address_index   smallint    not null check (address_index between 0 and 4),
    requested_at    timestamptz not null,
    status          text        not null default 'queued' check (status in ('queued', 'sent', 'failed')),
    error_class     text        check (error_class in ('retryable', 'permanent')),
    reason          text        check (reason in
        ('unsupported_format', 'too_large', 'no_address', 'sender_not_approved', 'smtp_failed')),
    status_at       timestamptz not null,
    idempotency_key text        not null check (char_length(idempotency_key) between 1 and 200),
    unique (user_id, idempotency_key),
    check ((status = 'failed') = (error_class is not null)),
    check (status = 'failed' or reason is null)
);
create index kindle_requests_by_user_book on kindle_requests (user_id, book_id, requested_at desc);
