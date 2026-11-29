-- Personal reading data: progress and bookmarks (INV-RDR-012, 013, 016). Row-level security on
-- every personal table: a request sets `app.user_id` for its transaction, and a missing setting
-- matches no row. FORCE makes the policy bind the owning role too.
create table progress (
    user_id    uuid         not null,
    book_id    uuid         not null,
    version_id uuid         not null,
    section_id uuid         not null,
    "offset"   integer      not null check ("offset" >= 0),
    percent    numeric(5,2) not null check (percent between 0 and 100),
    locator    text         not null check (char_length(locator) <= 2048),
    revision   bigint       not null check (revision >= 1),
    updated_at timestamptz  not null,
    primary key (user_id, book_id)
);
create index progress_recent on progress (user_id, updated_at desc, book_id);

create table bookmarks (
    id               uuid        primary key,
    user_id          uuid        not null,
    book_id          uuid        not null,
    anchor           jsonb       not null,
    section_id       uuid        generated always as ((anchor ->> 'section_id')::uuid) stored,
    "offset"         integer     generated always as ((anchor ->> 'offset')::integer) stored,
    anchored_version uuid        not null,
    anchor_state     text        not null check (anchor_state in ('placed', 'orphaned')),
    label            text        check (char_length(label) <= 200),
    created_at       timestamptz not null,
    unique (user_id, book_id, section_id, "offset")
);
create index bookmarks_by_book on bookmarks (user_id, book_id, created_at, id);

alter table progress enable row level security;
alter table progress force row level security;
create policy progress_owner on progress
    using (user_id = nullif(current_setting('app.user_id', true), '')::uuid)
    with check (user_id = nullif(current_setting('app.user_id', true), '')::uuid);

alter table bookmarks enable row level security;
alter table bookmarks force row level security;
create policy bookmarks_owner on bookmarks
    using (user_id = nullif(current_setting('app.user_id', true), '')::uuid)
    with check (user_id = nullif(current_setting('app.user_id', true), '')::uuid);
