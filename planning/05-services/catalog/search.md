# catalog - search design

Status: DRAFT (PostgreSQL full-text search, D-29; public metadata only, D-34; no catalog codes, D-36)

Public, Bengali-aware, ranked, safe. Under 5,000 books one database is enough: no search engine, no cache layer.

## Data flow

```
catalog tables --(same transaction as publish / unpublish / metadata change)--> search_docs (tsvector row)
                                                                                      |
                              PublicDocument only (no preview text, no user data) ----+--> query API
```

`search_docs` ([domain model](domain-model.md)) holds one row per publicly visible book: a `tsvector` over text normalized by the shared Bengali normalizer, plus exact keys, a sort key and facet arrays. A row exists iff the book is visible, so unpublish removes it in the same transaction (INV-CAT-009). A `rebuild` command regenerates every row from the tables; a `normalizer_version` mismatch triggers it. There is no event-fed index and no shadow rebuild (REQ-CAT-013).

## Fields and weights

| Field | Weight | Notes |
|---|---|---|
| title, subtitle | A | plus `title_exact_key` equality boost |
| contributor names and aliases | B | alias expansion includes Latin transliterations; loose-key forms for recall |
| series, category | C | |
| summary | D | from `PublicDocument` only; **preview text is never indexed** (D-34, REQ-CAT-012) |

The v1 design indexed preview text at weight D; that is dropped because public pages are metadata only.

## Normalization and query (REQ-CAT-010, 011)

1. One normalizer, one version, used by index and query: NFC, ZWJ/ZWNJ policy, digit folding, punctuation to separators, vowel signs always kept in the exact key; recall variants (ী/ি, ূ/ু, ণ/ন, শ ষ/স, ৎ/ত) go to a separate loose-key vector with lower weight so exact spelling ranks first. Idempotent: `normalize(normalize(x)) = normalize(x)`. The normalizer crate is shared with ingestion so the exact keys used for duplicate matching agree.
2. Latin query: expand through the alias table; Bengali: exact and loose; mixed: union (REQ-CAT-011, SHOULD).
3. Prefix matching on the last typed token (`:*`); a quoted phrase uses phrase search on the title.
4. Ranking: `ts_rank_cd` over the weights, exact-title and exact-author boosts, ties by `(title_sort, book_id)`.
5. Facets (writer, translator, editor, publisher, series, category, language): AND across facets, OR within one, counts equal result sizes for the same filter and snapshot (REQ-CAT-015, INV-CAT-008).
6. Sort: relevance (default), title (Bengali CLDR `bn` collation sort key, REQ-CAT-014), recent. Total, stable order.
7. Pagination: keyset on `(rank, book_id)` or the chosen sort key, opaque `after` token and `snapshot` token; `q` at most 200 characters; limit default 24, max 100; per-IP rate limit at the gateway (REQ-CAT-016, 017).

Typo tolerance is not part of plain FTS; it is offered only if spike S-01 shows it is needed and a `pg_trgm` decision is made (OPEN, needs the owner's approval as a contrib extension).

## Public-safety rules

- Index inputs are `PublicDocument` values; no code path from the full text, preview text or user-private data (REQ-CAT-012). Compile-fail test and a leak canary.
- Snippets are cut from the summary only.
- Non-visible books have no `search_docs` row; a reconciler compares ids and alerts on drift.
- An update is searchable within 30 s at p99 (REQ-CAT-013; provisional, O-7).

## Quality bar (REQ-CAT-018, SHOULD per O-5)

Judged query set (initial target at least 300 queries) across exact title, partial title, author only, author plus title, translator, publisher, series, category, variant spellings, Latin transliteration, typo, mixed script, no-result. Metrics MRR@10 >= 0.85 and recall@20 >= 0.95; a normalizer or weight change reruns the set. Targets stay provisional until the first measurement. MUST or SHOULD is **OPEN (O-5)**.

## Open items (not decided here)

1. Bengali quality spike S-01 (Q-1): measure the plain `simple`-configuration design on real data; options if the bar is missed: loose-key tuning, or `pg_trgm` on normalized title and author columns (needs approval).
2. Whether typo tolerance is required at all at this scale.

## As built (2026-11-30): query, index and reconciler

`GET /api/catalog/books?q=...` (`search_query.rs`, `search_index.rs`, migration 0007 `search_docs`). The index row is written by the publish transaction after the pointer switch (`search_index::reindex`: the old row is deleted and, when the book is visible, a new one inserted; contributor names include the aliases of their agents), so a book is searchable exactly when it is visible; preview text is never read. `doc` holds the exact keys of title and subtitle (weight A), contributors (B) and summary (D); `loose_doc` the same text folded to loose keys; `title_exact_key`, a Bengali collation sort key of the title, `language`, `published_at` and `normalizer_version` sit beside them. The query text (at most 200 characters, percent-decoded) goes through `ExactKey` and `FuzzyKey`; each term must match (`&`), the last one by prefix, at most 8 terms of at most 64 characters, and terms with a quote or backslash are dropped, so nothing reaches `to_tsquery` unescaped. A hit is `doc @@ exact or loose_doc @@ loose`; the rank is `ts_rank_cd(doc) + 0.4 * ts_rank_cd(loose_doc) + 1.0` when the title key equals the whole query key, rounded to six decimals. Order is `(rank desc, book_id asc)` with the keyset cursor `s<rank>~<book id>` (validated before use); `sort` may be absent or `relevance` with `q` and absent or `recent` without one. A text with no term, a bad percent escape, a bad cursor or a sort that does not fit is `validation_failed` naming the field. The reconciler (`search_index::reconcile`, run in a background task at startup) rebuilds every row when a visible book has no row for its current version or with another normalizer version, or a row belongs to a hidden book (verified with a deleted book). 5 database tests (`tests/search.rs`) and 7 unit tests. My choices: the 0.4 loose weight and the 1.0 title boost, ties by book id and not by title sort (the sort key is stored but not used yet), `ts_rank_cd` without normalization. Not done: facets and their counts, the `title` and `recent` sorts together with a query, the `snapshot` token, alias expansion for Latin queries beyond the aliases already indexed, typo tolerance (open decision on `pg_trgm`), the relevance judged set (TST-CAT, spike S-01), the `rebuild` as a host command (only the startup reconciler exists), and removal of the row by unpublish and delete (those routes do not exist yet; the reconciler covers them at the next start).

### Facet filters as built (2026-11-30)

`facets.rs` and migration 0008 (it empties `search_docs`, so the startup reconciler rebuilds every row with the new columns). `search_docs` now also holds the ids of the version's writers, translators, editors, publishers (the publisher agent and `publisher` credits), series and categories as arrays with GIN indexes; an agent merged into another counts under the target. The list route takes `writer`, `translator`, `editor`, `publisher`, `series`, `category` (UUIDs) and `language` (`bn` or `en`): a repeated parameter is an alternative within one facet (overlap), different facets all must hold, at most 20 values per facet (my choice), a bad value is `validation_failed` naming the facet. Facets work on the newest-first list and on a search alike; the newest-first list reads `search_docs` only when a facet is asked for, so browsing does not depend on the index being complete. Tests: 2 database tests in `tests/search.rs`, 4 unit tests. Not done: facet counts in the response (`facets?`), the `snapshot` token, `sort=title`, the `/browse/{facet}` routes.

### Sorts as built (2026-11-30)

`sort` takes `relevance` (needs `q`; the default with a query), `title` (with or without `q`; Bengali collation key of the title in `search_docs.title_sort`, then book id) and `recent` (publication time, newest first; without `q` it is the plain browse over `visible_books`, with `q` it runs through the index). Any other value, or `relevance` without a query, is `validation_failed` on `sort`. Each order has its own keyset cursor, named by its first character: `s<rank>~<id>` for relevance, `t<hex collation key>~<id>` for title, `r<micros>~<id>` with a query for recent (the plain browse keeps `<micros>-<id>`); a cursor of another order or any malformed one is `validation_failed` on `after`. 2 more database tests, 3 more unit tests. Not done: facet counts and the `snapshot` token (a page can still shift when a book is published between two requests), `/browse/{facet}`.

### Browse routes as built (2026-11-30)

`GET /api/catalog/browse/{facet}` (`browse.rs`; the gateway already lists both routes as public): `facet` is `writers`, `translators`, `editors`, `compilers`, `publishers`, `series` or `categories`, anything else is `not_found`. It lists the values that have at least one visible book as `{items: [{id, name, count}], next}`, counts from the same `search_docs` arrays the filters use (migration 0009 adds the `compilers` array and, like 0008, empties the index so the startup reconciler rebuilds it), ordered by name bytes (`"C"` collation) and id, keyset `after` = `<hex of the last name>~<id>`, `limit` 1 to 100 (default 24); any other query parameter is `validation_failed`. `GET /browse/{facet}/{id}` is the answer of `/books` with that facet value as a filter (same parameters `q`, `sort`, `after`, `limit`, other facets); an unknown or malformed id is `not_found`. `compiler` is now also a filter parameter of `/books`. 2 database tests. Not done: the Bengali alphabet order of the names (they sort by bytes), per-facet counts that follow the other active filters.
