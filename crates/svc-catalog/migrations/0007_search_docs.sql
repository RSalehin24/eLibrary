-- Public search (catalog search design): one row per visible book, written in the transaction
-- that changes what is visible (INV-CAT-009). `doc` holds the exact-spelling terms with the
-- weights of the design (title and subtitle A, contributors B, summary D); `loose_doc` the same
-- text folded to loose keys, ranked lower. No preview text and nothing private is ever indexed.

create table search_docs (
    book_id            uuid        primary key references books (id),
    version_id         uuid        not null references book_versions (id),
    doc                tsvector    not null,
    loose_doc          tsvector    not null,
    title_exact_key    text        not null,
    title_sort         bytea       not null,
    language           text        not null check (language in ('bn', 'en')),
    published_at       timestamptz not null,
    normalizer_version integer     not null check (normalizer_version > 0)
);
create index search_docs_doc on search_docs using gin (doc);
create index search_docs_loose_doc on search_docs using gin (loose_doc);
