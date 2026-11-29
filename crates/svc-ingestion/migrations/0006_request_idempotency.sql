-- Idempotency keys of `POST /requests` (HTTP conventions: `Idempotency-Key`, 24 h window). One row
-- per operator and key; a repeat with the same source returns the first request, a repeat with
-- another source is refused. The row holds no secret and no page text.

create table request_idempotency (
    actor       text        not null check (actor <> ''),
    key         text        not null check (char_length(key) between 1 and 200),
    url_key     text        not null check (url_key <> ''),
    request_id  uuid        not null references requests (id),
    created_at  timestamptz not null,
    primary key (actor, key)
);
create index request_idempotency_by_age on request_idempotency (created_at);
