# Catalog HTTP contract

Status: DRAFT · Service: [catalog](../../05-services/catalog/README.md) · Requirements: [CAT](../../02-requirements/cat-catalog.md) · Conventions: [README](README.md)

Catalog owns books, versions, metadata, contributors (agents), series, categories, publication state, metadata history, source links, assets (EPUB, cover) on its own volume, shelves, saved filters and the PostgreSQL full-text index. Books are identified by UUID and a unique `slug` (D-36); an old slug redirects permanently (`301` with `{redirect_to}`).

Reader-facing routes see only `published`, non-deleted versions by construction (REQ-CAT-002); `/manage/*` is the separate operator surface and the only place source links and non-published states appear. A version is born `published` (D-56; ingestion publishes only gate-passing artifacts in one transaction, no `draft` state). Version states: `published`, `archived` (with `archived_reason` `superseded` or `unpublished`), plus soft delete; there is no approval or rejection state and no approve or reject route (D-49).

## Public API (`/api/catalog`) - 31 routes

### Browse and search (public: metadata only, D-34)

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| GET | `/books` | public | list and search. Params: `q` (max 200 chars, Bengali normalization, Latin queries via alias table), facets `writer`, `translator`, `editor`, `publisher`, `series`, `category`, `language` (repeat for OR, distinct for AND), `sort` (`relevance`, `title`, `recent`; Bengali collation for `title`), `after`, `limit` (default 24, max 100), `snapshot`. Response `{items[{id, slug, title, contributors, cover_url, summary, series, categories}], next, snapshot, facets?}`; facet counts equal result counts for the same filter and snapshot | `validation_failed`, `rate_limited` |
| GET | `/books/{slug}` | public | metadata detail of a published book: title, credits with roles, series, categories, publisher, summary, language, cover, `has_preview`; never source URLs or preview text | `not_found` |
| GET | `/books/{slug}/cover` | public | cover image stream (`public, max-age=60`, ETag, nosniff); generated cover when none | `not_found` |
| GET | `/browse/{facet}` | public | facet index (`writers`, `translators`, `editors`, `compilers`, `publishers`, `series`, `categories`) with counts and keyset paging | `not_found` |
| GET | `/browse/{facet}/{id}` | public | books of one writer, series, category, etc.; same response as `/books` | `not_found` |

### Signed-in reader surface

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| GET | `/books/{slug}/preview` | preview | the stored `PreviewArtifact`: cover, metadata, summary, TOC, first N characters of the first chapter (N from D-05, 0 allowed); response marks preview text `noindex` (`X-Robots-Tag`) | `not_found`, `forbidden` |
| GET | `/books/{slug}/files` | browse | files tab: available formats, size, whether the caller may download, own Kindle delivery status | `not_found` |
| GET | `/books/{slug}/files/epub` | download | EPUB stream with `Range` support, filename from the slug; audit row | `forbidden`, `not_found` |
| POST | `/books/{slug}/kindle` | kindle | `{address_index}` (0 to 4, unknown fields refused) with a required `Idempotency-Key` (1 to 200 visible ASCII characters); creates a Kindle request (published current version, size cap, per-user rate limit of 10 per hour) and emits `kindle.requested`; 202 with `{request_id}`; the same key for the same book and address answers the first `request_id`, for another book or address `idempotency_conflict`; `kindle_not_available` when the user has no address at the index or the file is above the cap; the decision is identity's `/internal/check` (`kindle`) and the address count its `/internal/users/{id}`; `peer_unavailable` with `Retry-After` when identity does not answer; `private, no-store` | `forbidden`, `not_found`, `validation_failed`, `idempotency_conflict`, `kindle_not_available`, `rate_limited`, `peer_unavailable` |
| GET | `/books/{slug}/kindle-requests` | kindle | own requests for this book, newest first, at most 50: `{items: [{request_id, address_index, requested_at, status, error_class, reason}]}` with the status (`queued`, `sent`, `failed`, reason) reported back by notify; same decision as the send; `private, no-store` | `forbidden`, `not_found`, `peer_unavailable` |
| GET | `/shelf` | browse | "My Books" keyset list; a shelf never grants access | |
| PUT | `/shelf/{slug}` | browse | add (idempotent) | `not_found` |
| DELETE | `/shelf/{slug}` | browse | remove (idempotent) | |
| GET | `/saved-filters` | browse | own saved filters | |
| POST | `/saved-filters` | browse | `{name, query}`; applying a saved filter reproduces the identical query | `duplicate_saved_filter`, `limit_exceeded` |
| DELETE | `/saved-filters/{id}` | browse | delete own | `not_found` |
| GET | `/me/export` | session | the user's own catalog data as JSON: shelf entries and saved filters (D-55); the Settings screen bundles it with the identity and reader exports | |

### Management (`manage_catalog`; session completed TOTP where required)

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| GET | `/manage/books` | manage_catalog | operator list across all states (`state`, `q`, facets), paged | |
| GET | `/manage/books/{id}` | manage_catalog | full detail with versions, state, `revision`, source link fields | `not_found` |
| PATCH | `/manage/books/{id}/metadata` | manage_catalog | metadata command with `If-Match: <revision>`: title, credits, series, categories, publisher, summary, `preview_chars`, slug. Operator-owned fields are separate from source-owned ones; a re-import never overwrites an edit; `0` is distinct from null; a published book keeps at least one writer, translator, editor or compiler credit | `stale_revision`, `no_credit`, `slug_taken`, `validation_failed` |
| GET | `/manage/books/{id}/metadata-history` | manage_catalog | metadata version history | |
| GET | `/manage/books/{id}/versions` | manage_catalog | versions with state, build hash, artifact checksums | |
| POST | `/manage/books/{id}/archive` | manage_catalog | unpublish: `published` to `archived(unpublished)` (a manual action; the book is hidden at once); emits `book.unpublished` | `invalid_transition` |
| DELETE | `/manage/books/{id}` | manage_catalog (**OPEN, O-4**) | soft delete (tombstone); files, shelf entries and Kindle requests stop resolving; emits `book.unpublished` | `not_found` |
| GET | `/manage/books/export.csv` | manage_catalog (**OPEN, O-4**) | streamed CSV of the current filtered list (same params as `/manage/books`); cells starting with `=`, `+`, `-`, `@` neutralized, control characters quoted, row cap (provisional 5,000, O-7); audited | `export_too_large` |
| GET | `/manage/books/{id}/source` | manage_catalog | source links `{items: [{source_url, source_key, first_linked_at}]}`, oldest first (never exposed on reader routes); `404` for an unknown book | `not_found` |
| GET | `/manage/agents` | manage_catalog | contributors with aliases; `q` search | |
| GET | `/manage/agents/{id}` | manage_catalog | agent, aliases, credits | `not_found` |
| POST | `/manage/agents/{id}/aliases` | manage_catalog | add an alias (Bengali and Latin forms) | `validation_failed` |
| POST | `/manage/agents/merge` | manage_catalog | `{keep_id, merge_ids[]}`; audited, reversible, re-points credits atomically | `conflict` |
| POST | `/manage/agents/{id}/split` | manage_catalog | reverses a merge or separates credits | `invalid_transition` |

There is no manual EPUB upload and no manual physical-book route (D-42, D-01). Publishing is automatic when ingestion's gates pass (D-49); edit, unpublish and delete need `manage_catalog`; `operate` runs the import pipeline only.

## Internal API (`/internal`, service token) - 8 routes

| Method | Path | Caller | Purpose |
|---|---|---|---|
| PUT | `/internal/books/{id}/staged/{sha256}` | ingestion | stage one artifact (EPUB, cover or raw preview) for a later publish call (D-121): raw body, at most 50 MiB; stored write-once in the blob store only when the bytes hash to `sha256` (else `422 invalid_artifact`, nothing stored); `204`, idempotent; a staged file no version names is removed by the sweep job |
| POST | `/internal/books/{id}/versions` | ingestion | publish a gate-passing build: JSON metadata (at most 1 MiB, unknown fields refused) `{build_hash, source_hash, builder_version, ingestion_request_id?, source_url?, source_key?, slug, title, subtitle?, language, edition_label?, summary?, preview_chars, credits[{role, name}], epub_sha256, cover_sha256?, preview_sha256}` naming artifacts staged before (D-121); each is re-read and verified (sha256, EPUB structure, cover bytes, preview re-sanitized, the stored preview being the sanitized output). Idempotent on the build identity (a retry creates no second version; a replay answers `200` with the first call's body `{book_id, version_id, version_no, state}`, a new version `201`); artifacts accepted atomically; the version is born `published` in the same transaction (D-56), with no approval step (D-49); a newer version supersedes the older published one and emits `book.version_changed` (`replaced`) only, nothing is rewritten in ingestion; a hash mismatch or unstaged artifact (`invalid_artifact`), missing credit (`no_credit`), taken slug (`slug_taken`), bad field (`validation_failed`) or deleted book (`invalid_transition`) returns a typed 4xx (`catalog_rejected` in ingestion) and commits nothing; `id` is the book UUID chosen by ingestion (D-85; creates the book if absent with the sent slug; an existing book keeps its slug), so a retry with the same `id` and build identity cannot create a duplicate book or version. Size cap 50 MiB per artifact |
| GET | `/internal/books/{id}/versions/{version_id}/epub` | reader, notify | stream the EPUB of a version (`Range`), only for published versions or the reader's pending fetch of a just-published version (versions are born published, so this is the same rule); no scope check beyond the service token and allow-list. The file is read whole and matched against its SHA-256 before the first byte is sent: a version in `blocked_versions`, a missing file or one that fails its hash gives `500 internal_error` and never a partial body; a superseded, unpublished or deleted version, or a version of another book, gives `404`. One `bytes=` range gives `206` with `Content-Range`; several ranges or a malformed header are ignored (`200`, the whole file, as RFC 9110 allows); a range starting past the end gives `416` with `Content-Range: bytes */<len>` and an empty body (the error catalog has no code for it, I-33). Headers: `application/epub+zip`, `Accept-Ranges: bytes`, `ETag` from the hash, `no-store`, `nosniff` |
| GET | `/internal/books/{id}` | identity, reader, notify | `{id, slug, title, state, current_version_id, deleted}` for entitlement decisions and Kindle; `title` from the current version, else the latest; `state` is `published` when the current version is published, else `archived`; a soft-deleted book keeps its state and has `deleted: true`; an unknown id is `404` |
| GET | `/internal/books` | reader, ingestion | resync listing: published `{id, slug, version_id, epub_sha256}` keyset-paged (events are a trigger, not the only source): visible books only (the `visible_books` view), ascending by book id, `after=<book id>`, `limit` 1 to 500 (default 100), `{items, next}` with `next` the last id when more follow |
| POST | `/internal/books/match` | ingestion | duplicate matching input `{exact_key, authors[], translators[], category?, edition?: {publisher?, label?}, source_key?}` (`source_key` is the request's canonical source key, 64 hex characters, else `validation_failed`; the reply then carries `source`: `{book_id, slug, deleted}` of the book linked to that key, or `null`, whatever its title: rule 1) (body at most 256 KiB, unknown fields refused; every value must already be an exact key of the shared normalizer, else `validation_failed` naming the field, so a normalizer disagreement is never matched loosely; at most 100 authors and 100 translators). Candidates are books whose current version (or latest, for an unpublished or deleted book) has the same title exact key (`exact`) or only the same loose key (`near`); at most 50 in all, exact first, `truncated` when more matched. Each candidate: `{book_id, slug, version_id, title, title_exact_key, deleted, authors[], translators[], categories[], edition, evidence: {title, shared_authors[], category_shared, same_edition, same_translators}}` (authors are `writer` credits; absent publisher and label count as an equal edition). Reply `{normalizer_version, exact, near, truncated}`. Facts only: ingestion classifies (a translator difference gives a different book, D-92), nothing is merged |
| POST | `/internal/kindle-requests/{request_id}/status` | notify | delivery status `{status, error_class?, reason?}`: `status` one of `queued`, `sent`, `failed`; `failed` needs `error_class` (`retryable` \| `permanent`) and may carry `reason` (`unsupported_format`, `too_large`, `no_address`, `sender_not_approved`, `smtp_failed`); the others carry neither (`validation_failed`). Idempotent by request id and status: a repeat changes nothing, a late `queued` never moves a request back, the first final status wins and the other final status is `409 invalid_transition`; unknown request `404`. Reply `200 {request_id, status, error_class, reason}` with the stored status |
| GET | `/internal/events` | reader, ingestion | outbox pull: `book.published`, `book.unpublished`, `book.version_changed`, `kindle.requested` (also pulled by notify); `after` a cursor of at least 0 (default 0), `limit` 1 to 500 (default 100), envelope as in the [event catalog](../events/README.md) with `at` in RFC 3339 UTC with milliseconds; notify is served too (`kindle.requested`) |

Also on the internal port: `GET /internal/health`, `GET /internal/ready`, `GET /internal/contract`.

Catalog consumes `user.disabled`, `grant.changed` (and `user.deleted`, OPEN O-1) from identity to invalidate caches and to remove a deleted user's shelf and saved filters.
