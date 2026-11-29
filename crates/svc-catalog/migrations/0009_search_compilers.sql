-- The browse index lists compilers too (catalog contract, `/browse/{facet}`): one more array in
-- the derived `search_docs`, rebuilt from the tables by the startup reconciler.

delete from search_docs;
alter table search_docs add column compilers uuid[] not null default '{}';
create index search_docs_compilers on search_docs using gin (compilers);
