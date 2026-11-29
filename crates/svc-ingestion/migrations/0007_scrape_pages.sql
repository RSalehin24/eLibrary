-- Metadata of the scrape cache (domain model section 4). The page bodies are files under
-- `scrape/<request_id>/<sha256>`; no body is ever stored in a row. One row per request and page
-- key; a retry finds its rows and reuses the files instead of fetching again.

create table scrape_pages (
    request_id   uuid        not null references requests (id),
    url_key      text        not null check (url_key <> ''),
    kind         text        not null check (kind in ('landing', 'toc', 'lesson', 'topic', 'image')),
    http_status  integer     not null check (http_status between 100 and 599),
    sha256       text        not null check (sha256 ~ '^[0-9a-f]{64}$'),
    size_bytes   bigint      not null check (size_bytes >= 0),
    path         text        not null check (path <> ''),
    leaf_state   text        not null check (leaf_state in ('text', 'empty_at_source', 'unreachable', 'locked')),
    fetched_at   timestamptz not null,
    primary key (request_id, url_key)
);
