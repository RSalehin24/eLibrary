# Reader HTTP contract

Status: DRAFT · Service: [reader](../../05-services/reader/README.md) · Requirements: [RDR](../../02-requirements/rdr-reader.md) · Conventions: [README](README.md) · [ADR-0023](../../04-architecture/adr/0023-reader-renders-whole-book.md)

Reader builds a sanitized reading copy of each published EPUB (on `book.published`), serves the **whole rendered book** as one package against a reading ticket (D-28), and stores per-user progress, bookmarks, highlights and notes. The EPUB file itself is never served by the reader and there is no per-chapter content route. Honest limit: a whole book in the browser can be copied; controls are entitlements, short tickets, rate limits and an audit log of opens, not DRM.

Ticket flow: `open` asks identity to decide (`read` scope, publication state, read-once rule) and to mint the ticket; each book request is verified by identity (D-37) with `redeem: true`, which consumes read-once exactly once per account and book.

## Public API (`/api/reader`) - 19 routes

"+ ticket" means the `X-Reader-Ticket` header is required in addition to the session (REQ-RDR-016). Its value is `<ticket_id>.<secret>` (D-136): `open` returns the ticket in that form, the reader splits it at the first dot and gives both parts to identity's `verify`; a value without a dot, with a bad id, an empty secret, or an id other than the path's `{ticket_id}` is `403 ticket_invalid` and identity is not asked. Rows owned by the user are readable and writable only by that user (user id from the verified header plus row-level policy).

### Opening and the book

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| POST | `/books/{slug}/open` | read | decide and mint: `{ticket, ticket_id, expires_at, version_id, book: {id, slug, title}}`. Rate limited per user (30 opens per hour, [limits](../../04-architecture/cross-cutting/limits.md)); audited. A book on the shelf grants nothing; a non-published or deleted book is `not_found` for readers | `forbidden`, `not_found`, `read_once_consumed`, `copy_unavailable`, `rate_limited` |
| GET | `/books/{slug}/copy` | read | reading-copy state for the current version: `building`, `ready`, `failed` (for the "still building" screen); a withdrawn copy (book unpublished or deleted) is not reported as a state: the book is `not_found`; no side effect | `not_found` |
| GET | `/tickets/{ticket_id}/book` | read + ticket | the whole rendered book in one response: `{book_id, version_id, parser_version, manifest, toc, chapters[{id, title, html}], resources[{id, media_type, sha256, data}]}`; chapter HTML is sanitized (`SafeHtml`), links rewritten to package resources; restrictive CSP, nosniff, `private, no-store`; redeeming consumes read-once once, a retry with the same ticket does not | `ticket_invalid`, `ticket_expired`, `read_once_consumed`, `copy_unavailable`, `forbidden` |
| GET | `/tickets/{ticket_id}/search` | read + ticket | in-book search `?q=` over the reading copy, results `{section_id, snippet, offset}` (SHOULD, REQ-RDR-023) | `ticket_invalid`, `ticket_expired` |

As built (2026-11-29): `GET /books/{slug}/copy` answers `{state, version_id}` (the Ready copy, else the newest Building or Failed one; identity must allow `read`). `open` answers `{ticket, ticket_id, expires_at (RFC 3339), version_id, book: {id, slug, title}}`; a copy that is not Ready gives `503 copy_unavailable` with `Retry-After`, and only a user identity allows is told. The book route needs the session and the header `X-Reader-Ticket: <ticket>`; it finds the book and version through the `opens` row of the ticket id (the route carries only the id), refuses a ticket opened by another user with `ticket_invalid`, verifies with identity and `redeem: true`, then serves the package file with `Content-Security-Policy: default-src 'none'; frame-ancestors 'none'; sandbox`. Every open and redemption writes one insert-only `opens` row; 30 opens per user per hour.

Session-only routes as built: `GET /me/progress` answers `{items: [{book_id, slug, title, section_id, offset, percent, revision, updated_micros}], next}` (`limit` 1 to 100, `after` is the previous `next`); `DELETE /bookmarks/{id}` answers 204, and any id that is not the caller's, a repeat included, is `not_found`; `GET /me/preferences` answers the saved set or the defaults with `revision` 0, `PUT /me/preferences` replaces it (`theme` in system, light, dark, sepia; `font_family` 1 to 60 characters; `size` 12 to 40; `line_height` 1.0 to 3.0; `margins` in narrow, normal, wide; unknown fields refused; `revision` rises by one per save); `GET /me/export` answers `{progress, bookmarks, preferences}` of the caller only. The internal `GET /internal/copies` answers `{items: [{book_id, version_id, state}], next}` in key order (`limit` up to 500, `after` is `<book id>_<version id>`) and only to catalog.

A ticket is refreshed by calling `open` again (one silent re-open in the web app, then a message); there is no refresh chain.

### Progress, bookmarks, highlights, notes

Anchor shape used everywhere: `{section_id, offset, quote?: {exact, prefix, suffix}}`. Items carry `anchor_state`: `placed` or `orphaned` (re-anchored on a version change; never deleted, resolving never errors).

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| GET | `/books/{slug}/progress` | read + ticket | own progress `{section_id, offset, percent (0-100), locator, revision}` | |
| PUT | `/books/{slug}/progress` | read + ticket | idempotent upsert; `revision` must increase, a stale write is a no-op returning the stored value; locator length bounded | `validation_failed` |
| GET | `/books/{slug}/bookmarks` | read + ticket | own bookmarks | |
| POST | `/books/{slug}/bookmarks` | read + ticket | `{anchor, label?}`; the same bookmark twice returns the existing one with `created: false` (200), never a 500 | `limit_exceeded` |
| DELETE | `/bookmarks/{id}` | session | delete own; needs no book access | `not_found` |
| GET | `/books/{slug}/highlights` | read + ticket | own highlights and notes for the book | |
| POST | `/books/{slug}/highlights` | read + ticket | `{anchor, color, kind: highlight|quote, note?}`; five colours defined once (`yellow`, `green`, `blue`, `pink`, `purple`); note up to 10,000 chars; up to 5,000 per book | `limit_exceeded`, `validation_failed` |
| PATCH | `/highlights/{id}` | session | edit colour, note, kind (`If-Match`) | `stale_revision`, `not_found` |
| DELETE | `/highlights/{id}` | session | delete own | `not_found` |

Notes are modelled as the optional `note` text of a highlight; a separate free-standing note resource is not defined (design assumption, see report).

### Own data across books

| Method | Path | Scope | Purpose | Errors |
|---|---|---|---|---|
| GET | `/me/progress` | session | progress across books (library "continue reading"), paged | |
| GET | `/me/notes` | session | all own annotations across books with deep-link data `{slug, anchor, anchor_state}`; orphans listed | |
| GET | `/me/preferences` | session | reader preferences: theme (`system`, `light`, `dark`, `sepia`), font family, size, line height, margins. Stored per user in the reader service (D-48). | |
| PUT | `/me/preferences` | session | replace preferences (D-48) | `validation_failed` |
| GET | `/me/export` | session | all own reading data as JSON (REQ-RDR-017) | |
| GET | `/me/annotations/export` | session | `?format=md|json` notes and highlights export (SHOULD) | |

## Internal API (`/internal`, service token) - 2 routes

| Method | Path | Caller | Purpose |
|---|---|---|---|
| GET | `/internal/copies` | catalog, ops checks | `{book_id, version_id, state}` keyset listing for the drift reconciliation (reader copies against catalog published versions) |
| (none) | no erase route | | D-138: the reader reads identity's `user.deleted` event instead (`state-machines.md`, "Account events as built") |

Also on the internal port: `GET /internal/health`, `GET /internal/ready`, `GET /internal/contract`. The reader exposes no event outbox; it consumes `book.published`, `book.unpublished`, `book.version_changed` (catalog) and `user.disabled`, `grant.changed` (identity) from stored cursors and rebuilds missing copies on startup.
