-- Highlights and notes (reader domain model, `highlights`; INV-RDR-014): one row per mark, the
-- note is a field of it. Row-level security like the other personal tables.
create table highlights (
    id               uuid        primary key,
    user_id          uuid        not null,
    book_id          uuid        not null,
    anchor           jsonb       not null,
    anchored_version uuid        not null,
    anchor_state     text        not null check (anchor_state in ('placed', 'orphaned')),
    color            text        not null check (color in ('yellow', 'green', 'blue', 'pink', 'purple')),
    kind             text        not null check (kind in ('highlight', 'quote')),
    note             text        check (char_length(note) <= 10000),
    revision         bigint      not null check (revision >= 1),
    created_at       timestamptz not null,
    updated_at       timestamptz not null,
    check (char_length(anchor -> 'quote' ->> 'exact') between 1 and 5000)
);
create index highlights_by_book on highlights (user_id, book_id, created_at, id);

alter table highlights enable row level security;
alter table highlights force row level security;
create policy highlights_owner on highlights
    using (user_id = nullif(current_setting('app.user_id', true), '')::uuid)
    with check (user_id = nullif(current_setting('app.user_id', true), '')::uuid);
