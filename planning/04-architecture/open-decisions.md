# Open decisions (need the owner's answer)

Status: DRAFT

Each decision blocks a named gate. A recommendation is given so a "yes" is enough. Answered decisions move to [DECISIONS](../DECISIONS.md). Questions are asked as selectable questions (see CLAUDE.md). Source: `_replan/open-points.md` (raised by plan writers 2026-11-19); not decided here.

| ID | Decision | Options | Recommendation | Blocks |
|---|---|---|---|---|
| Q-5 | How do the reader routes marked "read + ticket" (progress, bookmarks, highlights, search) find the ticket id? The ticket identity mints is random hex without its id, and those routes carry no ticket id in the path, so identity's `verify` (which needs `ticket_id`) cannot be called from the header alone. | (a) a second header `X-Reader-Ticket-Id` next to `X-Reader-Ticket` (b) `X-Reader-Ticket: <ticket_id>.<secret>` as one value (c) the client puts the ticket id in the path for these routes (d) these routes need only the session and the identity `read` check, no ticket | (b): one header, no route change, the secret stays out of URLs, and the book route can accept the same form; a contract line and `reader.md` change | REQ-RDR-016 routes: `GET`/`PUT /books/{slug}/progress`, bookmarks list and create, highlights, search |
| Q-6 | Startup resync of reading copies (state machines: "rebuilds missing copies on startup"): catalog's `GET /internal/books` returns no EPUB hash, but `reading_copies.epub_sha256` is required and the build verifies against it. Where does the resync get the hash? | (a) catalog adds `epub_sha256` and `current_version_id` to `GET /internal/books` (b) the resync trusts the fetched bytes and stores their hash (no verification for resynced copies) (c) no resync, republish events are the only trigger | (a): keeps the verification, small catalog change | startup resync, drift reconciliation `GET /internal/copies` |
| O-1 | Identity events for the reader (`user.disabled`, `grant.changed`, `user.deleted`) and the erase route `POST /internal/users/{id}/erase` (reader contract). | (a) consume `user.deleted` from identity's event feed and drop the erase route (b) keep the internal erase route, identity calls it (c) both | (a): one mechanism, the cursor and replay logic exist already; reads stay safe because every redeem is verified by identity | erasure of reader data on account deletion (REQ-RDR-017) |

