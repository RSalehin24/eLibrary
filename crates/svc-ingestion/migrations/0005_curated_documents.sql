-- Curated documents and review items (domain model section 5). A curated document is the one
-- authoritative copy of what curation decided; the row is write-once and the JSON lives in a
-- file named by `doc_path`. Review items are what a person must look at, one per kind and
-- document.

create table curated_documents (
    id                uuid        primary key,
    request_id        uuid        not null references requests (id),
    version_no        integer     not null check (version_no >= 1),
    doc_path          text        not null check (doc_path <> ''),
    doc_hash          text        not null check (doc_hash ~ '^[0-9a-f]{64}$'),
    ruleset_hash      text        not null check (ruleset_hash ~ '^[0-9a-f]{64}$'),
    validation_status text        not null check (validation_status in ('ready', 'needs_review', 'invalid')),
    issues            jsonb       not null default '[]'::jsonb,
    forced            boolean     not null default false,
    created_at        timestamptz not null,
    unique (request_id, version_no)
);

create function curated_documents_guard() returns trigger language plpgsql as $$
begin
    raise exception 'curated_documents is write-once';
end;
$$;
create trigger curated_documents_write_once before update on curated_documents
    for each row execute function curated_documents_guard();

create table review_items (
    id                  uuid        primary key,
    request_id          uuid        not null references requests (id),
    curated_document_id uuid        references curated_documents (id),
    kind                text        not null
                        check (kind in ('IncompleteSource', 'LockedSource', 'LowConfidenceEntity',
                                        'AmbiguousStructure', 'ConservationFailure', 'SourceDrift',
                                        'BuildFailed', 'CatalogRejected')),
    payload             jsonb       not null,
    state               text        not null default 'open' check (state in ('open', 'resolved', 'dismissed')),
    resolution          jsonb,
    resolved_by         text,
    resolved_at         timestamptz,
    created_at          timestamptz not null,
    constraint review_items_resolved_has_who
        check (state = 'open' or (resolved_by is not null and resolved_at is not null)),
    unique (curated_document_id, kind)
);
create index review_items_open on review_items (request_id) where state = 'open';
