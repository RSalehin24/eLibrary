# reader - state machines

Status: DRAFT

## Reading copy lifecycle (REQ-RDR-001, 004; INV-RDR-001, 004)

```
 book.published / replaced --> Building --ok--> Ready --book.unpublished / deleted--> Withdrawn
                                  |--retryable error (attempts < max)--> Building
                                  +--permanent or exhausted--> Failed --operator rebuild or startup resync--> Building
 Withdrawn --book.published again (undelete / restore)--> Building (or Ready if the hash matches)
```

| From | To | Trigger | Guard |
|---|---|---|---|
| (none) | Building | `book.published` or `book.version_changed` (`replaced`) only, startup resync of a missing copy | no Ready copy for `(book_id, version_id)`; job idempotent |
| Building | Ready | build finished | `content_hash` computed; package file renamed into place; in one transaction the new Ready replaces the previous Ready copy of the same book (partial unique index) |
| Building | Building | retryable error (catalog unreachable, timeout, any answer but 200 or 404) | attempts below the cap (6), backoff 1 min, 5 min, 30 min, 2 h, 6 h held in `copy_jobs.claimed_until`; each claim counts as an attempt, so a build that crashes is capped too |
| Building | Failed | permanent error or attempts exhausted | typed `error_code` stored and the job dropped: `not_an_epub`, `package_too_large`, `unsafe_archive`, `parse_error` (from the structure reader), `hash_mismatch` (bytes differ from the event's `epub_sha256`), `source_missing` (catalog answers 404), `internal_error` (the parse task panicked), `fetch_failed` (six transient failures) |
| Failed | Building | manual rebuild or resync | operator action audited |
| Ready | Withdrawn | `book.unpublished` (archived or deleted) for this book | files kept until the retention sweep |
| Withdrawn | Building | `book.published` for the same `(book_id, version_id)` | idempotent |

Only Ready is served. A new version builds beside the old Ready copy and replaces it atomically; the replaced copy becomes Withdrawn (reason `replaced`), so a ticket still bound to the old version gets `copy_unavailable` on redeem and web re-opens silently (one retry) to get a ticket for the new version; the reader never serves a mixed copy. (Assumption: whether identity itself rejects a ticket for a superseded version is not specified in the identity contract; listed in the report.) `Failed` and `Building` copies are never served. Annotations are never touched by a copy change except for the re-anchoring step ([anchors](anchors.md)).

## Ticket (state names are identity's: Minted, Redeemed, Expired; minted and verified by identity, not stored here; REQ-RDR-005..007, 009)

```
 (none) --open: identity allows read + published + read-once rule--> Minted
 Minted --verify redeem (valid)--> Redeemed(read-once consumed once)
 Redeemed --verify again, same ticket (reload)--> Redeemed (no new consumption)
 Minted|Redeemed --15 min--> Expired (ticket_expired)
 Minted|Redeemed --grant.changed / user.disabled / unpublish (seen by identity at verify)--> rejected (typed denial ticket_invalid)
```

Every redemption asks identity (D-37); the reader keeps no ticket row, only `opens` audit rows. The reader's events `user.disabled`, `grant.changed`, `book.unpublished` additionally drop cached state; correctness does not depend on them because the next verify is rejected. Refresh is calling `open` again (one silent re-open in web, then a message); there is no refresh chain.

## Read-once (REQ-RDR-009; model [ReadOnce.tla](../../03-correctness/formal-models/tla/ReadOnce.tla), to be re-checked against the verify trigger)

```
 Unconsumed --first successful redeem--> Consumed (terminal per account and book)
```

Consumption happens inside identity's `verify` with `redeem: true`, after the reader has confirmed the copy is Ready and before streaming starts; it is one atomic insert, so two simultaneous redemptions consume it once. Open never consumes; a missing or Building copy, an invalid or expired ticket never consumes. Same ticket again is a reconnect, not a new opening. A new ticket after consumption is denied `read_once_consumed`. Residual risk: a transfer that fails after consumption stays consumed; an admin can reset it in identity (documented). The rule applies to every role.

## Progress (REQ-RDR-012)

One register per `(user, book)`: a write applies iff `new.revision > stored.revision`; otherwise it is a no-op returning the stored value. Idempotent PUT.

## Bookmark and highlight

`Created --(Edited)*--> Deleted` (hard delete by the owner). Bookmark create is idempotent on `(user, book, section, offset)`; delete is idempotent. Anchor state: `placed <-> orphaned` across version changes; never deleted by a version change ([anchors](anchors.md)).

## Event consumption (pull; REQ-RDR-024)

```
 loop: GET source /internal/events?after=cursor -> apply each event idempotently and advance the cursor in one transaction -> sleep when empty
```

| Event | Handler (idempotent) |
|---|---|
| `book.published` | enqueue copy build unless a Ready copy exists for the key |
| `book.version_changed` (`replaced`) | enqueue build; after Ready, run re-anchoring (D-46) |
| `book.unpublished` | mark copies Withdrawn; unknown book is a no-op |
| `user.disabled`, `grant.changed` | set the account flag in `reader_users` (see "Account events as built"); keep the highest `grant_version` |
| `user.deleted` | erase the user's reading data and tombstone the account (D-138; see "Account events as built") |

A lost cursor resynchronizes from `GET /internal/books`; startup rebuilds missing copies.

## Account events as built (2026-12-01, D-136 to D-138)

**Ticket header.** `POST /books/{slug}/open` answers `ticket` as `<ticket_id>.<secret>` (and still `ticket_id` apart); `GET /tickets/{ticket_id}/book` reads `X-Reader-Ticket` in that form through `reading::ticket_header`, the one parser the other ticket-gated routes will use. A bare secret, a bad id, an empty secret or an id that differs from the path is `403 ticket_invalid` before identity is asked.

**Startup resync (D-137).** `resync.rs`: `resync(hub, now)` pages through catalog's `GET /internal/books` (500 a page, at most 500 pages), queues a build for every listed (book, version) through the same `Published` handler the events use (the listing carries `version_id` and `epub_sha256`, so a resynced copy is verified like any other), and only after the whole listing was read withdraws live copies that are not listed. A failing or endless listing withdraws nothing. The runner repeats it each round until it succeeds once. 4 database tests (`tests/resync.rs`).

**Identity events (D-138).** `identity_events.rs` pulls identity's `GET /internal/events` with its own cursor (`event_cursors.source = 'identity'`), one page per transaction like catalog's. Migration 0006 `reader_users (user_id, active, grant_version, deleted_at, updated_at)`: `user.disabled` sets `active = false` and the grant version; `grant.changed` with a higher grant version sets `active = true` (identity raises the version when it re-enables an account); a change with an older version is stale; the flag is information for operators and never grants anything, identity decides every read. `user.deleted` writes the tombstone (`deleted_at`) and deletes the user's rows in `progress`, `bookmarks` and `preferences` in the same transaction (`PERSONAL_TABLES`; a test fails when a table with a `user_id` column is neither listed nor named as kept: `opens`, whose insert-only audit rows stay until their one-year retention ends, and `reader_users`); a replay and any later event for a tombstoned account change nothing. `personal::scoped` gives a tombstoned account no `app.user_id`, so row-level security shows it nothing and refuses every write (fails closed even if a session were still alive). Highlights, when built, must join `PERSONAL_TABLES`. 5 database tests (`tests/identity_events.rs`, the personal tables checked as the restricted role). There is no erase route.

## Ticket-gated personal routes as built (2026-12-01)

`ticketed.rs`: `GET`/`PUT /api/reader/books/{slug}/progress` and `GET`/`POST /api/reader/books/{slug}/bookmarks`, each behind one gate: the gateway's token proves the user; `X-Reader-Ticket: <ticket_id>.<secret>` (D-136) is parsed; the `opens` row of the ticket must have been issued to this user; the book and version it names must be the copy whose slug is the path's (an old or other slug is `403 ticket_invalid`); identity's `verify` is asked with `redeem: false` (a read-once grant is consumed by the book route only), and its answer maps as the book route's does (`ticket_invalid` 403, `ticket_expired` 410, `read_once_consumed`; identity silent is `503 peer_unavailable` with `Retry-After`). Nothing is written before the gate passes. `GET progress` answers the stored `{section_id, offset, percent, locator, revision}` or `404` when there is none yet; `PUT` takes a `NewProgress` (unknown fields refused; offset at least 0, revision at least 1, percent 0 to 100, locator at most 2,048 characters, else `validation_failed` on `body`) and answers what is stored, so a stale write returns the newer value. `GET bookmarks` answers `{items}` oldest first; `POST` takes `{anchor, label?}` (label at most 200 characters, a valid anchor) and answers `201` with `created: true`, or `200` with `created: false` and the existing bookmark at that place, or `422 limit_exceeded` at 1,000 per book. Bodies are read up to 64 KiB (my choice). 6 database tests (`tests/ticketed.rs`). Not built: highlights and notes (they must join `PERSONAL_TABLES`), in-book search, per-book routes for a book whose copy was withdrawn after the ticket was issued (the ticket still names the copy row, so they keep working until the ticket expires).

## Highlights and notes as built (2026-12-01)

`highlights.rs`, migration 0007 `highlights` (row-level security like the other personal tables; `PERSONAL_TABLES` lists it, so account erasure removes it). The five colours are `yellow`, `green`, `blue`, `pink`, `purple` (my names, defined once in `highlights::COLORS` and the table's check; the web's tokens follow), kinds `highlight` and `quote`. `GET /books/{slug}/highlights` and `POST /books/{slug}/highlights` sit behind the ticket gate: the body is `{anchor, color, kind, note?}`; the anchor must carry a quote (a highlight marks text; offset at least 0, quote 1 to 5,000 characters, context at most 64), the note at most 10,000 characters, unknown fields refused, `validation_failed` names the first bad field; `201` with the stored highlight (`revision` 1, `anchor_state` `placed`, the ticket's version as `anchored_version`), `422 limit_exceeded` at 5,000 per book. `PATCH /highlights/{id}` and `DELETE /highlights/{id}` need the session only: the patch takes `If-Match: <revision>` (quotes allowed, missing or non-numeric is `validation_failed`) and a body of `color`, `kind` and `note` (a text, or `null` to clear; at least one, nothing else); a changed highlight's revision rises by one; a revision that is not the stored one is `412 stale_revision`; an id that is not the caller's, or a repeat delete, is `404`. `GET /me/export` now includes `highlights`. 5 database tests in `tests/ticketed.rs`; the erasure test counts all four personal tables. `GET /me/notes` (session): `{items, next}` of the user's highlights across books, most recently changed first (`limit` 1 to 100 default 20, `after` the previous `next`, `<micros>_<id>`; anything else `validation_failed`); each item has the highlight fields plus `book_id`, the `slug` of the book's newest live copy (`null` when none) and `updated_micros`; orphaned anchors are listed. `GET /me/annotations/export?format=md|json` (session, json by default, anything else `validation_failed`) is a download (`Content-Disposition: attachment`): json is the list of the user's highlights with `book_id`; Markdown has one `## <slug>` section per book (the book id when it has no live copy) and one `- [colour] "quoted text"` bullet per highlight with its note as `  > ` lines. 2 more database tests. Not built: re-anchoring on a new version (so `anchor_state` stays `placed`).

## In-book search as built (2026-12-01)

`search.rs`, `GET /api/reader/tickets/{ticket_id}/search?q=` behind the ticket gate with the id in the path (the header's id must equal it, else `403 ticket_invalid`; identity verifies without redeeming). `q` is percent-decoded, trimmed and NFC, 1 to 100 characters (my limit); it must be the only parameter; anything else is `validation_failed` on `q`. The Ready copy's package file is read and hash-checked (a missing or altered file is `503 copy_unavailable`), the text layer of each chapter is computed (D-127) and the query is looked for ignoring case (a character is lower-cased only when that stays one character, so offsets stay aligned; Bengali is compared as written). The answer is `{items: [{section_id, snippet, offset}]}` in reading order, at most 50 (my limit), matches never overlapping; `offset` counts UTF-16 units from the start of the section's text layer, the coordinate anchors use; a snippet is up to 40 characters each side, newlines as spaces, trimmed. The work runs on a blocking thread. 6 unit tests and 2 database tests (`tests/ticketed.rs`). Not built: highlighting several words, diacritic folding, a hit limit per section.

