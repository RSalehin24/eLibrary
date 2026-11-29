-- Reading copies, their build jobs and the event cursors (reader domain model).
-- title and language are filled when the copy is built; the publish event carries neither.
create table reading_copies (
    book_id        uuid        not null,
    version_id     uuid        not null,
    slug           text        not null check (char_length(slug) between 1 and 200),
    epub_sha256    text        not null check (epub_sha256 ~ '^[0-9a-f]{64}$'),
    state          text        not null check (state in ('building', 'ready', 'failed', 'withdrawn')),
    title          text,
    language       text,
    parser_version integer,
    package_path   text,
    package_bytes  bigint      check (package_bytes > 0),
    section_count  integer     check (section_count >= 0),
    content_hash   text,
    error_code     text,
    attempts       integer     not null default 0 check (attempts between 0 and 10),
    built_at       timestamptz,
    withdrawn_at   timestamptz,
    created_at     timestamptz not null,
    updated_at     timestamptz not null,
    primary key (book_id, version_id),
    check (state <> 'ready' or (package_path is not null and content_hash is not null
                                and title is not null and language is not null)),
    check (state <> 'failed' or error_code is not null),
    check (state <> 'withdrawn' or withdrawn_at is not null)
);
create index reading_copies_by_slug on reading_copies (slug);
-- One served copy per book (INV-RDR-004).
create unique index reading_copies_one_ready on reading_copies (book_id) where state = 'ready';

create table copy_jobs (
    book_id       uuid        not null,
    version_id    uuid        not null,
    reason        text        not null check (reason in ('published', 'resync')),
    queued_at     timestamptz not null,
    claimed_until timestamptz,
    attempts      integer     not null default 0 check (attempts >= 0),
    primary key (book_id, version_id)
);

create table event_cursors (
    source     text        primary key check (source in ('catalog', 'identity')),
    cursor     bigint      not null check (cursor >= 0),
    updated_at timestamptz not null
);
