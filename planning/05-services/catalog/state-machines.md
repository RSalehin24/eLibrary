# catalog - state machines

Status: DRAFT

## Naming

The states are `published` and `archived` plus soft delete (REQ-CAT-001, INV-CAT-001). There is no `draft` (D-56: a version is born `published`), no `in_review` and no `rejected` state (D-49). Mapping of the planning brief words (no new states):

| Brief word | Stored as |
|---|---|
| candidate | not a catalog state: a build that has not passed every gate stays in ingestion's review queue and never reaches catalog |
| superseded | `archived` with `archived_reason = superseded` (a newer version was published) |
| unpublished | `archived` with `archived_reason = unpublished` (operator unpublish) |
| deleted | book-level tombstone (`books.deleted_at`), not a version state |

## Version publication (REQ-CAT-001, 021, 022; INV-CAT-001, 021, 022)

```
 ingestion publish (gates passed, one transaction) --> published --unpublish--> archived(unpublished)
                                                                  |        ^                       |
                                                                  |        +------restore----------+
                                                                  +--newer version published--> archived(superseded)
```

| Transition | Who | Guards | Effects (one transaction) |
|---|---|---|---|
| publish (intake) | service token (ingestion) | build identity `(book_id, build_hash)` unused, else return the existing version; artifacts verified (sha256, EPUB structure, cover bytes, preview re-sanitized); credit rule; slug free; book not deleted; size cap | insert version, assets, credits, `metadata_revisions` (source `ingestion`); state `published` (born published); set `current_version_id` and `latest_version_id`; previous published version to `archived(superseded)`; upsert `search_docs`; resolve `raw_name` credits; event `book.published`; when it supersedes an older version also `book.version_changed` (`replaced`) and no `book.unpublished` (the older version is archived silently; an ingestion request that built it stays as it is, nothing is rewritten); audit (actor: ingestion service) |
| unpublish | `manage_catalog` | version `published` | `archived(unpublished)`; `current_version_id = NULL`; delete `search_docs`; event `book.unpublished` (`archived`); audit |
| restore | `manage_catalog` | latest archived version, assets verified, book not deleted | `published`; pointer and search document restored; events `book.published`; audit |
| soft delete | `manage_catalog` (**OPEN O-4**) | any book | `books.deleted_at`; pointer kept so undelete restores; visibility predicate false; search document removed; shelf, files, Kindle stop resolving; event `book.unpublished` (`deleted`); blobs kept until the retention purge |
| undelete | `manage_catalog` | within retention | clear `deleted_at`; re-index if a published version exists; event `book.published` |

A publish call that fails a guard (hash mismatch, missing credit, slug taken, book deleted) returns a typed 4xx and commits nothing; ingestion records it as `catalog_rejected` (a failed-gate hold in its review queue, never a visible book). Illegal transitions return `409 invalid_transition`. Persistent state is the enum; in code the transitions consume a typed value, so a transition not in the table does not compile. The only paths to visibility are `publish` and `restore`. At most one published version per book (partial unique index). A failed build is never visible (REQ-CAT-001). Details of immutability and file retention: [versions](versions.md).

## Metadata edit (REQ-CAT-006)

`current revision r --PATCH If-Match r--> revision r+1 (history row appended)`; a stale `If-Match` is rejected, never merged. A published book keeps at least one qualifying credit or the command fails with `no_credit`. Field ownership: `source value -> operator override (effective) -> [new version changes source value] -> override flagged stale (still effective) -> operator keeps it or accepts the source`.

## Agent merge

`active -> merged(into)` with an `agent_merges` record; credits re-pointed in one transaction; split restores from the record; the target must be active.

## Asset write

`receiving (temp file) -> hashed -> fsync -> renamed into the blob store -> row inserted -> committed with the version`. A crash before commit leaves an orphan blob, swept after 24 h.

## Kindle request

`queued (row plus kindle.requested event, one transaction) -> sent | failed` (status reported by notify; notify's Queued and Retry report `queued`, Sent reports `sent`, Rejected, Preflight failure and Failed report `failed` with the reason, see [notify state machines](../notify/state-machines.md)). A limit breach returns 429 before any row is written. Idempotent on `(user_id, Idempotency-Key)`. Allowed only for a published version within the size cap.

## Event consumption (identity events)

`cursor n -> fetch page -> apply invalidation idempotently -> cursor n+k` in one transaction; a restart repeats at most one page.

## Search document

`absent -> present (publish, restore, undelete) -> absent (archive, delete)`; the `rebuild` command recomputes all rows from tables; rebuilt and incremental result sets must be equal (REQ-CAT-013).

## As built: management reads, unpublish and soft delete (2026-11-30)

`manage.rs`, routes under `/api/catalog/manage` for a session whose identity `check` allows the global scope `manage_catalog` (the gateway forwards them as protected; `403 forbidden` on a deny, `503 peer_unavailable` when identity does not answer). `GET /manage/books` lists every book in every state, newest first (`state` of `published`, `archived` or `deleted`, keyset `after` = `<created micros>-<id>`, `limit` 1 to 100, default 20) as `{id, slug, title, state, current_version_id, latest_version_id, revision}`; `GET /manage/books/{id}` adds the versions (`id`, `version_no`, `state`, `archived_reason`, `build_hash`). `POST /manage/books/{id}/archive` (unpublish) needs a published, undeleted book (else `409 invalid_transition`): in one transaction the version becomes `archived(unpublished)`, `current_version_id` is cleared, the book's `search_docs` row is removed, `book.unpublished` (reason `archived`) is written under the outbox order lock and an `audit_log` row `book.archive` with actor `user:<id>` is appended. `DELETE /manage/books/{id}` is the soft delete: `deleted_at` and `deleted_by` set, the pointer kept, the search row removed, `book.unpublished` (reason `deleted`) only when the book was still published, audit `book.delete`; a repeat is `204` and writes nothing, an unknown id is `404`. 5 database tests (`tests/manage.rs`). Not done: the metadata `PATCH` with `If-Match` and its history, the source link route, agents and their merge, the CSV export (O-4), the `q` and facet filters of the manage list.

### Metadata edit as built (2026-11-30)

`metadata.rs`: `PATCH /api/catalog/manage/books/{id}/metadata` with `If-Match: <revision>` (the book's `revision`, quotes allowed) and a JSON body of `title`, `subtitle` (null clears), `summary` (null clears) and `slug`, unknown fields and an empty body refused (`validation_failed` naming the field; title 1 to 500 characters after display normalization, subtitle at most 500, summary at most 10,000, slug as the public slug rule at most 200). A wrong revision is `412 stale_revision` and nothing changes; an edit that changes nothing returns the book at the same revision. A real edit, in one transaction under the book row lock, updates the book's current (else latest) version row (the title keys follow the title), records each changed text field as an operator override in `field_overrides` (`source_value_hash` is the hash of the value replaced, so `null` and a text stay distinct), appends a `metadata_revisions` row (`source` `operator`, `changes` as field to `[old, new]`, a snapshot), moves a changed slug through `book_slugs` (the old slug redirects, a slug another book holds is `409 slug_taken`, a book may take back its own earlier slug), raises `revision` by one and refreshes the search row. `GET /manage/books/{id}/metadata-history` lists the revisions, newest first, at most 200. A later import keeps the edit: `apply_overrides` runs in the publish transaction right after the new version row, writes the override value over the imported one and sets `stale` when the imported value differs from the one the operator edited away from (the override stays effective). 4 more database tests in `tests/manage.rs`. Not done: editing credits, series, categories, publisher and `preview_chars` (so the `no_credit` rule has no edit to guard yet), accepting the source value (clearing a stale override), a slug override that survives an import, an audit row for edits (the history table is the record), the `edition_label` field.

### Agents as built (2026-11-30)

`agents.rs`, `manage_catalog` routes: `GET /api/catalog/manage/agents` (active agents, ordered by id, keyset `after` = the last agent id, `limit` 1 to 100 default 20, `q` a name part matched on the exact key of the name or of an alias, at most 200 characters) with `{id, kind, display_name, aliases[{alias, script}]}`; `GET /manage/agents/{id}` adds the credits of the current (else latest) version of each non-deleted book (`book_id`, `slug`, `role`); `POST /manage/agents/{id}/aliases` with `{alias}` (1 to 300 characters whose key is not empty, at most 50 per agent, unknown fields refused) stores it with its script (`latin` when every character is ASCII, else `bengali`), keys and loose key, ignores a repeat, and re-indexes every book that credits the agent in the same transaction, so the alias finds the book at once. A merged agent is `404`. 3 database tests. Not done: `POST /agents/merge`, `/agents/{id}/split` and the `agent_merges` record, deleting an alias, agent kind edits.

### Agent merge and split as built (2026-11-30)

`agent_merge.rs`: `POST /api/catalog/manage/agents/merge` with `{keep_id, merge_ids}` (1 to 20 distinct ids, none equal to `keep_id`; unknown fields and a bad shape are `validation_failed`). In one transaction (agent rows locked in id order) every merged agent gets `merged_into = keep`, its credits, `publisher_agent_id` links and aliases move to the kept agent, its own name becomes an alias of the kept agent (so the old name still finds the books), and `agent_merges` records what moved (`moved_credits`: credits as version, role, ordinal; publisher version ids; the aliases with their keys); the affected books are re-indexed and `agent.merge` is audited. An unknown agent is `404`, one that is already merged `409 conflict`. `POST /manage/agents/{id}/split` undoes the agent's latest merge: the recorded credits and publisher links that still point at the kept agent go back, the aliases go back and the own-name alias is removed from the kept agent, `merged_into` is cleared, books are re-indexed and `agent.split` is audited; an agent that is not merged is `409 invalid_transition`. 2 more database tests (merge, split, refusals). Not done: a split of only some credits (the contract's "separates credits"), unmerging an older merge than the latest, merging agents of different kinds is allowed (no kind check, my choice).

### Credits edit as built (2026-11-30)

`PATCH /manage/books/{id}/metadata` also takes `credits`: the whole list `[{role, name}]`, checked by the publish intake rules (known roles, a name whose key is not empty, no repeat of a name in one role, at most 100), so a list with no writer, translator, editor or compiler is `422 no_credit` and nothing changes; an empty list is `validation_failed`. The list replaces the version's credits in the same transaction (agents are found by exact key among the active ones or created, ordinals follow the order within each role). Credits are compared as a canonical list (roles in name order, names in their order within the role) so a different order of roles is no change. The edit is recorded as the override `credits` and in the history, and the search row (writers, translators and so on) is refreshed. A later import keeps the edited credits and flags the override stale when the import's credits differ from the ones the operator edited away from; `apply_overrides` now runs after the version's credits are written. 3 more database tests. Not done: series, categories, publisher and `preview_chars` edits, accepting the source value, a credit order that survives a role regrouping.

### Taxonomy edit as built (2026-11-30)

`taxonomy.rs`: the metadata `PATCH` also takes `series` (up to 10 `{name, ordinal?}`, a name once each, the number digits with at most one point, up to 12 characters), `categories` (up to 20 names, distinct by exact key) and `publisher` (a name, or `null` to clear). The intake writes none of them, so the edit is how they are set: series and top-level categories are found by exact key or created, the publisher is the active organization agent with that key or a new one. A series number another book already has in the same series is `409 conflict` and nothing changes. Each is an override and a history entry like the other fields, and `apply_overrides` carries them to a new version (flagged stale only when the import's value differs from the edited-away one, which today is never, since the import sends none). The browse index, the facets and the search row follow. 3 more database tests. Not done: nested categories, series renaming.

## As built: restore and undelete (2026-11-30)

`restore.rs`, two more management routes behind `manage_catalog` (same `operator` check as the others): `POST /manage/books/{id}/restore` and `POST /manage/books/{id}/undelete`; both answer with the book as `GET /manage/books/{id}` shows it (`200`). **Restore** needs a book that is not deleted, has no current version and has a `latest_version_id` whose version is `archived` (any reason; `409 invalid_transition` otherwise, `404` for an unknown id). A version named in the view `blocked_versions` (a file that failed the verify job) is refused with `422 invalid_artifact` and nothing changes. In one transaction under the book row lock the version becomes `published` (`archived_reason` cleared, `state_changed_at` now), `current_version_id` is set and `revision` raised, the search row is rebuilt, `book.published` is written under the outbox order lock with the payload publish uses (`book_id`, `slug`, `version_id`, `version_no`, `epub_sha256`, so the reader revives or rebuilds the copy), and the audit row `book.restore` (actor `user:<id>`) is appended. **Undelete** needs a deleted book (`409 invalid_transition` otherwise): `deleted_at` and `deleted_by` are cleared, `revision` raised, the search row rebuilt, the audit row `book.undelete` written, and `book.published` only when a published version was kept (an archived and deleted book stays hidden and silent; restore then brings it back). `manage.rs` now exports `insert_event` and `insert_audit` for this. 5 database tests (`tests/restore.rs`). My choices: no retention window is checked at undelete (the purge job and its delay are TBD-P0 and nothing purges yet), restore takes the latest version, not a chosen one. Not done: restoring an older version than the latest.

## As built: source links (2026-11-30)

The publish metadata takes two optional fields, `source_url` (the canonical URL: `http://` or `https://`, 1 to 2,048 characters, no control characters; my limit) and `source_key` (SHA-256 of it in hex, ingestion's canonical key); both or neither, else `validation_failed` naming the missing or bad one. In the publish transaction, after the replay check, `book_sources` gets the row (`on conflict (source_key) do nothing`); when the key is already linked to another book the call returns `409 conflict` and the whole transaction, including a book created by it, is rolled back. The same key again for the same book changes nothing, so a new version of the book repeats it freely. `POST /internal/books/match` takes an optional `source_key` and answers with `source: {book_id, slug, deleted}` for the book linked to it, or `null`, apart from the title candidates (rule 1 of the duplicate decision: a deleted book still counts, ingestion decides what to do). `GET /manage/books/{id}/source` (`manage_catalog`) lists `{source_url, source_key, first_linked_at}`; it is the only place a source link shows (the public detail was checked for it). `books.source_key` of the domain model is not written: `book_sources` carries the link, one row per key. 5 database tests (`tests/sources.rs`). Not done: ingestion sending the fields (its publish call is not built), a route to unlink or move a source, `books.source_key`.

## Account events as built (2026-12-01, D-138)

`account_events.rs` pulls identity's `GET /internal/events` in the background (a round every 5 seconds, started at startup with `ELIBRARY_UPSTREAM_IDENTITY` and catalog's own service key; identity's feed already lists catalog as a caller). The cursor is `account_event_cursor` (migration 0011), moved in the transaction of the page it covers. `user.deleted` (`{user_id}`) deletes that user's rows in `shelf_entries`, `saved_filters` and `kindle_requests` (`ERASED_TABLES`); a replay changes nothing, other events and unusable payloads are ignored, a failing identity changes nothing. `download_log` and `audit_log` stay: they are insert-only audit with a one-year retention and hold only the user id (`KEPT_TABLES`); a test fails when a table with a `user_id` column is in neither list. Notify's delivery of an erased Kindle request reports back to a `404`, which ends its retrying. 3 database tests (`tests/account_events.rs`).

## Operator list `q` as built (2026-12-01)

`GET /manage/books?q=` keeps the books whose shown version (current, else latest) has a title key that contains the key of `q`: `q` is percent-decoded and trimmed, 1 to 200 characters (my limit), and its `ExactKey` must not be empty (a text of no letters or digits would match everything); the match is `position(key in title_exact_key)`, so no character of `q` acts as a pattern. It combines with `state`, `after` and `limit`; the order and the cursor are unchanged. A bad escape, an empty, blank or over-long `q`, a `q` of no letters or digits and a repeated `q` are `validation_failed` on `q`. 3 more database tests in `tests/manage.rs`. Not done: the facet filters of the manage list, a search of the other fields.

