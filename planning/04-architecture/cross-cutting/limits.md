# Limits (every resource is bounded)

Status: DRAFT (values marked provisional await the P0 baseline, O-7 (D-81, D-88, D-91, D-96); values not in the NFR set are assistant proposals)

Each limit is a named constant in `platform-config`, validated at startup, enforced in
code, and tested at limit−1, limit, limit+1 (INV-PLT-008). Values are initial; change
through this table.

| Area | Limit | Value | On exceed |
|---|---|---|---|
| HTTP | request body (JSON) | 1 MiB (provisional, O-7) | 413 `body_too_large` |
| HTTP | internal artifact upload (ingestion to catalog; no manual upload, D-42) | 50 MiB (the Kindle mail limit) | 413 |
| HTTP | profile image | 2 MiB (provisional, D-88) | 413 / 422 `invalid_image` |
| HTTP | header size / count | 16 KiB / 100 | 431 |
| HTTP | request timeout (read endpoints / write / admin export) | 5 s / 15 s / 120 s | 504 `timeout` |
| HTTP | per-IP rate, anonymous | 20 req/s burst 60 | 429 + `Retry-After` |
| HTTP | login attempts | 5 / 15 min per account, 20 / 15 min per IP | 429 uniform |
| Search | query length | 200 chars | 400 |
| Lists | public page size (default / max) | 24 / 100 (provisional, O-7) | 422 |
| Search | facet values returned | 100 | truncated flag |
| Lists | admin page size | 100 (provisional, O-7) | 422 |
| Exports | CSV rows | 5,000 (provisional, O-7) | 422 `export_too_large` |
| Accounts | Kindle addresses | 5 | 422 |
| Reader | highlights per book per account | 5,000 | 422 |
| Reader | note length | 10,000 chars | 422 |
| Sessions | idle / absolute | 12 h / 30 d | expiry |
| Reading ticket | TTL | 15 min (900 s) | expiry; reopen |
| Reader | opens per user | 30 / hour | 429 |
| Links | password link TTL | 24 h (setup 7 d) | expiry |
| Passwords | length (characters) | 12 to 128, plus a built-in deny list of common choices (provisional, owner may change; `domain-credentials`) | validation at creation, not at sign-in |
| TOTP | code, step, drift | 6 digits, 30 s step, one step either side accepted; the last accepted step only increases | `domain-credentials`, INV-IDN-005 |
| Acquisition | concurrent requests per source host | 2 | queued |
| Acquisition | delay between pages (default) | 0.5 s | delay |
| Acquisition | requests per automation run / attempts per request | 50 / 3 | stop run / failed |
| Acquisition | per-page bytes / per-book pages | 5 MiB / 5,000 | job → Review |
| Acquisition | fetch retries (per URL) | 4, exponential 2 s→60 s, jitter | mark failed |
| Ingestion | job attempts | 3 | Failed |
| Ingestion | job lease / heartbeat | 120 s visibility timeout, heartbeat every 30 s (provisional, D-96) | lease expiry, job re-queued |
| Ingestion | concurrent jobs (global / per source) | 2 / 2 | queued |
| Ingestion | block count per document | 200,000 | job → Review |
| Ingestion | retry back-off base | 30 s (provisional, D-96) | next attempt delayed |
| Ingestion | `job_log` retention | 30 d (provisional, D-96) | pruned by job |
| Ingestion | re-fetch cooldown | 6 h (provisional, D-96) | request refused until cooldown ends |
| Ingestion | expiring window | 3 d (provisional, D-96) | flagged expiring |
| Catalog | package size | TBD-P0 (provisional, D-91) | 422 |
| Library | saved filters per account | TBD-P0 (provisional, D-91) | 422 |
| Reader | progress writes per account | TBD-P0 (provisional, D-91) | 429 |
| Catalog | purge delay | TBD-P0 (provisional, D-91) | n/a (delay before permanent removal) |
| Builders | EPUB size | 50 MiB | build fails typed |
| Catalog | EPUB entries / declared expanded size at intake | 10,000 / 512 MiB (provisional, assistant proposal) | 422 `invalid_artifact` |
| Catalog | preview file at intake (`domain-html` `MAX_PREVIEW_BYTES`) | 512 KiB (provisional, assistant proposal) | 422 `invalid_artifact` |
| Catalog | cover file / side at intake | 5 MiB / 1 to 4,000 px (provisional, assistant proposal) | 422 `invalid_artifact` |
| Catalog | orphan blob delay / sweep period / sweep batch (`ORPHAN_DELAY`) | 24 h (files.md) / 1 h / 500 (period and batch provisional, assistant proposal) | n/a (older unnamed blobs removed) |
| Catalog | verify batch / period (`VERIFY_BATCH`) | 32 assets / 5 min (provisional, assistant proposal) | n/a (rest checked in later rounds) |
| Gateway | open SSE streams (total / per user) | 20 / 3 (provisional, D-88) | 429 |
| Gateway | per-upstream concurrency | 64 (provisional, D-88) | 503 |
| Kindle | requests per user | 10 / hour (provisional, D-88) | 429 `rate_limited` |
| Events | pull batch / retention | 500 (default 100) / 30 d and only past all consumer cursors | 422 `validation_failed` outside 1 to 500; alert on cursor lag > 5 min |
| Catalog | internal resync listing page (`GET /internal/books`) | 1 to 500, default 100 (provisional, assistant proposal) | 422 `validation_failed` |
| Audit | retention | 1 year (D-40) | pruned by job |
| DB | statement timeout | 5 s (read) / 30 s (write) | error |
| DB | pool size per service | 10 | queued, then 503 |
| Memory | per-request allocation guard | 64 MiB via bounded readers | abort |
