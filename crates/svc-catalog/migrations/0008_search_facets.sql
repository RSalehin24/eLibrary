-- Facet columns of the search index (catalog search design, "Normalization and query" 5): the
-- ids of the writers, translators, editors, publishers, series and categories of the current
-- version, so a filter is an array overlap. The index is derived data: existing rows lack the
-- new columns, so they are dropped and the startup reconciler rebuilds them from the tables.

delete from search_docs;

alter table search_docs
    add column writers     uuid[] not null default '{}',
    add column translators uuid[] not null default '{}',
    add column editors     uuid[] not null default '{}',
    add column publishers  uuid[] not null default '{}',
    add column series_ids  uuid[] not null default '{}',
    add column category_ids uuid[] not null default '{}';

create index search_docs_writers on search_docs using gin (writers);
create index search_docs_translators on search_docs using gin (translators);
create index search_docs_editors on search_docs using gin (editors);
create index search_docs_publishers on search_docs using gin (publishers);
create index search_docs_series on search_docs using gin (series_ids);
create index search_docs_categories on search_docs using gin (category_ids);
