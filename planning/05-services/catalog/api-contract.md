# catalog - API contract (summary)

Status: DRAFT

The endpoint list is owned by [07-contracts/http/catalog.md](../../07-contracts/http/catalog.md) (31 public routes, 8 internal routes plus health, ready, contract). This page does not repeat it; it records how the service honours the cross-cutting rules.

## Surfaces

| Surface | Routes | Rule |
|---|---|---|
| Public | `/books`, `/books/{slug}`, `/books/{slug}/cover`, `/browse/*` | no session, metadata only (D-34), rate limited at the gateway, `Cache-Control: public, max-age=60` with ETag |
| Signed-in | preview, files, EPUB, Kindle, shelf, saved filters | scopes `preview`, `browse`, `download`, `kindle`; per-book decisions asked from identity; `private, no-store` for downloads |
| Management | `/manage/*` | `manage_catalog`; the only surface showing non-published states and source links |
| Internal | `/internal/*` | service token; ingestion publishes, reader and notify stream the EPUB, notify reports Kindle status, consumers pull events |

## Rules honoured

- **Scope declaration**: every route declares its scope in code; a route without one stops startup (fail closed). Tests: TST-CAT-011.
- **One visibility filter**: reader-facing handlers take `Visible<Book>`; a deleted or non-published book is `404 not_found`, identical to an unknown slug (deny reasons `book_not_published` and `book_deleted` map to 404 for subjects without `manage_catalog`).
- **GET is side-effect free** (REQ-CAT-032): handlers use a read-only connection; the only write on a GET is the audit row of an EPUB download.
- **Concurrency**: `If-Match: <revision>`; stale gives `412 stale_revision`; no merging.
- **Errors**: `validation_failed`, `stale_revision`, `slug_taken`, `no_credit`, `invalid_transition`, `duplicate_saved_filter`, `limit_exceeded`, `kindle_not_available`, `export_too_large`, `conflict`; envelope and statuses in the [error catalog](../../07-contracts/error-catalog.md).
- **Pagination**: keyset with opaque `after` and `snapshot` tokens; default 24, max 100 (provisional, O-7).
- **Idempotency**: `POST /internal/books/{id}/versions` on the build identity `(book_id, build_hash)`, artifacts staged first by `PUT /internal/books/{id}/staged/{sha256}` (write-once by hash, D-121); `PUT/DELETE /shelf/{slug}` idempotent; Kindle send on `Idempotency-Key`; status callback on `(request id, status)`.
- **Own data export** (D-55): `GET /me/export` returns shelf entries and saved filters as JSON, session scope, owner only.
- **CSV export**: streamed, same filter and snapshot as the list, cell neutralization for `=`, `+`, `-`, `@`, row cap (provisional 5,000), audited. Scope **OPEN (O-4)**.
- **Files**: never served by Caddy or the gateway; catalog streams after its own scope and state check, with `Range` ([files](files.md)).

## Open items

- C-2 resolved (D-85): ingestion chooses the book UUID in `POST /internal/books/{id}/versions`; publishing is idempotent.
- C-3 resolved (D-86): `POST /internal/books/match` is kept and is part of the brief.
- O-4 and O-1 as in the [README](README.md).

## As built: shelf, saved filters and the catalog export (2026-11-30)

`shelf.rs`, migration 0010, behind identity's global `browse` scope (the gateway forwards the paths as protected). `GET /api/catalog/shelf` lists the user's books that are visible now, newest added first (keyset `after` = `<added micros>-<book id>`, `limit` 1 to 100, default 24) as the same cards as `/books`; an entry whose book was unpublished or deleted is hidden on read and kept (INV-CAT-025), so the book returns when it is published again. `PUT /shelf/{slug}` adds a visible book (idempotent, `204`; an unknown, hidden or old slug is `404`); `DELETE /shelf/{slug}` removes the entry for any slug the book ever had (`204`, idempotent). `GET /saved-filters` lists the user's own, newest first; `POST /saved-filters` with `{name, query}` stores a filter: `name` 1 to 100 characters, `query` an object whose keys are `q`, `sort`, `writer`, `translator`, `editor`, `compiler`, `publisher`, `series`, `category` or `language` with a text or a list of texts, and the list query it stands for must pass the list route's own validation (so `limit`, `after`, an unknown key, a bad id or `sort=relevance` without `q` are `validation_failed`); the same name twice for one user is `409 duplicate_saved_filter`, more than 50 per user (my limit, not in the limits table) `422 limit_exceeded`, both under the user's advisory lock. `DELETE /saved-filters/{id}` deletes the user's own (`204`; another user's id or an unknown one is `404`). `GET /me/export` (session only) returns `{shelf: [{book_id, added_at}], saved_filters}` of the caller and nothing of anyone else's. 6 database tests (`tests/shelf.rs`). The identity user-deletion hook is DONE (2026-12-01, D-138, state-machines "Account events as built"). Not done: applying a saved filter on read (the client sends the stored query), the preview route.

### Preview route as built (2026-11-30)

`GET /api/catalog/books/{slug}/preview` (`preview_route.rs`, the gateway forwards it as protected): the caller's identity decision on scope `preview` for the book decides (`403` on a deny, a book reason is `404`, `503` when identity is silent); the book must be visible (an old slug, archived, deleted and unknown are one `404`). The answer is the book's public detail (the same fields as `/books/{slug}`) plus `preview: {html}`, the sanitized artifact the intake stored for the current version (read from the blob store, hash-checked; a missing or altered blob is `500`), or `preview: null` when the version has none. Headers `X-Robots-Tag: noindex` and `Cache-Control: private, no-store`. 2 database tests in `tests/shelf.rs`. Not done: the table of contents of the preview (the intake does not store one) and the "first N characters" cut (the stored artifact is already cut at publish; `preview_chars` is not applied again).
