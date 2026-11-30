# Runbook: the first real run on the owner's machine

Status: DRAFT (D-145, D-146, D-147, 2026-12-01)

The goal is to show the whole stack working on real data on the owner's own machine before anything is hosted: one real book from the source through scrape, curate, build, audit, epubcheck and publish, then read, search, download and a Kindle send. Claude never sees the credentials: the owner puts them in git-ignored files, and the platform reads them at run time.

## Files the owner prepares (none is ever committed)

| File | Content | Mode |
|---|---|---|
| `deploy/secrets/source_site.json` | `{"host": ..., "email": ..., "password": ...}` of the owner's own account on the source site (template: `deploy/examples/source_site.example.json`) | 0400 |
| `deploy/secrets/smtp_password` | the password of the mailbox made for this application, one line (**later**: mail is deferred, D-147) | 0400 |
| `deploy/local/real.env` | the relay's host, port, security (`starttls` or `tls`), user, from-address and `ELIBRARY_KINDLE_SENDER_APPROVED` (template: `deploy/examples/local-real.example.env`) (**later**, D-147) | 0644 |

**Mail is deferred (D-147):** the owner is rebuilding their mail system, so the first real run uses no relay. The first admin is activated with the one-time link that `seed-first-admin` prints on the host (no mail), other accounts are not needed, and the Kindle send is verified later. When the new mailbox is ready, real mail goes only to addresses the owner owns (the first admin, a second test account, the owner's Kindle address).

## Session renewal (D-146, changes D-03)

A session cookie expires, and the platform must keep running without the owner. So the worker gets its session itself:

1. The session lives in a state file in the ingestion data volume (mode 0600, never in the database, never in a log or a job payload); the secret file holds only the account login.
2. When a probe or a scrape sees a login page, a 401 or 403, or the session is within 2 days of its expiry, the worker submits the site's login form once with the account in `source_site.json` and stores the new session.
3. Safeguards: at most 3 login attempts in 24 hours; a failed login (wrong password, a challenge or captcha page, a second factor, a lockout notice) stops all automation for that host, marks the credential `expired` and raises the alert; it is never retried in a loop; the client keeps its honest User-Agent and does not bypass bot protection or captchas; the password is read from the file only at login and is never logged, stored in the database or put in an error message.
4. The manual fallback stays: if renewal is blocked, the owner logs in in a browser and puts a cookie in `deploy/secrets/source_cookie` (the [cookie runbook](source-cookie-expired.md)); the worker uses it until it expires.

## Order of the run

1. Stack up in Compose without a relay; first admin (`seed-first-admin`, one-time link printed on the host), sign-in, TOTP.
2. A probe of the source (login, then one fetch of the landing page) with the credential state shown in the console.
3. One real book: scrape (one request, the cache is kept outside git), curate (review items shown), duplicate check, build, audit, epubcheck, publish.
4. The book is read in the reader, searched and downloaded. The Kindle send waits for the new mailbox (D-147).
5. Every gap found is fixed and written down in [INCONSISTENCIES](../../INCONSISTENCIES.md) or the plan; only then a second book.

Scraped pages and books are third-party content: they stay in the git-ignored data volume and are never committed.
