# Acquisition

Status: DRAFT (reconciled with the Postgres-queue design, D-03, D-30, D-31; tables and job semantics: [domain model](../domain-model.md), [state machines](../state-machines.md))

The only impure stage. Everything it fetches is kept as files in the scrape cache; everything after it is a pure, reproducible function of that cache. Requirements: REQ-ING-010, 011, 012, 018, 027.

## Source adapter interface

```rust
pub trait SourceAdapter {
    fn kind(&self) -> SourceKind;
    fn canonicalize(&self, input: &str) -> Result<UrlKey, UrlError>;                   // /books/<slug>/ only
    fn list_catalog(&self, cursor: Cursor) -> Result<CatalogPage, JobError>;            // archive listing (sync job)
    fn discover(&self, landing: &ScrapedPage) -> Result<Vec<TocPageRef>, JobError>;    // paginated TOC pages
    fn fingerprint(&self, page: &ScrapedPage) -> StructureFingerprint;                  // drift detection
}
pub struct SourceClient(/* GET only: no method parameter, no body, no form encoder */);
```

`SourceClient` exposes only `get(url) -> Response`. There is no way to issue POST, PUT or DELETE or to submit a form (D-03, INV-ING-010): the type has no such method, and a lint forbids constructing another HTTP client in the crate. A future non-GET action needs a new owner decision, not a code change. The legacy "mark complete" form submission is gone.

Access uses only the owner's own account via a cookie the owner supplies (D-99); go-live gate G6 is no longer blocked on the source's permission. CI and tests still use fixtures only.

## Fetch policy

| Aspect | Rule |
|---|---|
| Host allow-list | only configured source hosts (and allow-listed image hosts); redirects are re-checked; TLS verification cannot be disabled; no DNS or direct-IP fallback |
| Politeness | one in-flight request per source host, 0.5 s delay between pages plus jitter (setting `page_delay_ms`), honours `Retry-After`; bounded concurrency from settings |
| User-Agent | honest, names the project and a contact address; no evasion of bot protection. When the source challenges the client the operator supplies a fresh cookie (credential flow) and nothing else |
| Retries | typed, never by text. Network error and timeout are `retryable`; 429 is `rate_limited` with retry-after; other 4xx and a changed layout are `permanent`; 401, 403 or a login page is `auth_required` and parks the request in `awaiting_credential`. Default 3 attempts per request, back-off by re-queueing, never by sleeping |
| Bounds | per page 5 MiB, per book 5,000 pages, TOC pagination loop detection by page signature, 50 requests per automation run, timeouts per request (so one unit of work stays well under the lease length) |
| Cancel | the cancel flag is read before every page; the cursor (next page index) is persisted so retry resumes |
| Output | page bodies and images written atomically as files `/data/ingestion/scrape/<request_id>/<sha256>`, metadata row `scrape_pages`; removed by retention (7 days after a terminal state, 30 days at the latest); no body in any row |

## Scrape manifest and cache layout (design note, 2026-11-29)

What `curate` reads. The cache directory `/data/ingestion/scrape/<request_id>/` holds the page bodies as `<sha256>` files (unchanged) and one `manifest.json`, written atomically (temp file and rename) when the scrape job ends and again whenever a later scrape changes a page. The manifest holds no page text. It is derived from the `scrape_pages` rows plus what only the adapter knows (the contents), so `curate` is a pure function of the manifest, the page files, the ruleset and the overrides.

| Field | Content |
|---|---|
| `book` | the book id ingestion chose for this request |
| `landing` | `{url_key, sha256, state}` of the book's landing page (front matter; back matter after the contents) |
| `toc` | the unified contents in source order, every contents page merged by the adapter: `{path, title, depth}` per entry, the shape `domain-structure::TocEntry` takes (the adapter's `discover` finds the pages, so it is the one place that already reads the contents markup) |
| `pages` | one `{url_key, sha256, state}` per fetched chapter page, `state` as `leaf_state` (`text`, `empty_at_source`, `locked`, `unreachable`); matched to the contents by `url_key == path`, in any order |
| `hints` | the title and author the source gives, to recognise echoes in the front matter |

Rules the composer (`crates/domain-compose`, a pure function `compose(manifest, rules, loader)`) applies:

1. **Which pages are read.** Only the landing page and the pages that a node of the Type A tree names are parsed. A manifest page no node asks for (for example a cross-reference) is listed in `unused_pages` and never read, so its blocks never enter the ledger.
2. **Regions of the landing page.** Its content blocks are the front matter. The adapter marks the contents list inside the content with a chrome class of reason `Navigation`; the first such chrome block that comes after the first content block is the marker, and the content blocks after it are the back matter. Furniture before the content (a site header) or after all of it (a footer) is not a marker and moves nothing. No marker means no back matter. This is my reading of the source's layout and is not checked against a real page: the first fixture set from the owner's account decides it (open item).
3. **Completeness (REQ-ING-018).** Every leaf of the contents is counted: `fetched` (blocks found), `empty_at_source` (state `empty_at_source`, or a page that held only chrome) or missing (`locked`, `unreachable`, a cache file that is gone, an unreadable page, or no manifest entry). `missing` must be empty to build; each case is also an `Issue`, never silent. A parent page is optional.
4. **Conservation.** Every block and chrome block of every page read goes into one ledger; chrome is dropped as `SourceChrome`, the tree and the front and back placement account for the rest, and `verify` runs before the result is returned. A lost block is `ComposeError::Conservation`, never a pass.
5. **Block ids** include the page's url key as well as its hash (I-42), so two chapters with identical bodies stay apart.
6. **The file** (`svc-ingestion::manifest::parse`, strict): one JSON object with `version` 1, `book` (UUID), `landing` and `pages[]` (`{url_key, sha256, state}`), `toc[]` (`{path, title, depth}`) and `hints` (`{title, author}`, each text or null); a missing field, a wrong type, an unknown key or state, a depth above 255, more than 20,000 entries (my limit) or a file over 16 MiB (my limit) is refused with its reason. Entities from the book-information slot: `domain-compose::facts_of` ([entities](../entities/README.md)).
7. **Type B (a source with no contents list), built 2026-11-30.** An empty `toc` makes the landing page the whole book (`compose_single`; a non-empty `toc` with no chapter entry stays `NoContents`). `split_single` cuts the page's blocks: the body starts at the first block that scores at the Type B threshold and is not front furniture (an echo of the hinted title or author, a front-heading name, a dedication marker); the back matter starts at the first heading-like block after that whose whole text is a back-heading entry; no boundary at all means no front and the whole page is the body. The front and back go through the same classification as Type A; the body goes to `build_type_b`, and an inconsistent boundary set is `ComposeError::Ambiguous` (code `ambiguous_structure`, review, nothing built). Without a hinted title the result is `NoTitle`, with no body block `NoBody`. Completeness counts the one page (`expected` 1); manifest pages are listed as `unused_pages`. The cut rules are my choice and unchecked against a real page (open item, the first fixture set decides); `Rules` gained `type_b`. 5 new tests in `crates/domain-compose/tests/compose.rs`.
8. **The `scrape` executor, built 2026-11-30** (`svc-ingestion::scrape`, orchestration README "The `scrape` executor as built"): the manifest writer (`manifest::render`, byte for byte what `parse` reads), the cache (`scrape_cache`, migration 0007 `scrape_pages`), the GET-only client trait with the status judgement (`scrape_client`) and the adapter trait (`scrape_adapter`). The real HTTPS client waits on Q-9 and the real adapter on the first fixture set, so the executor is not registered in the worker binary yet.
9. **Not here yet:** the real HTTPS client and adapter, images and the cover, the label and template file readers, the manifest writer (the scrape job) and the `curate` executor.

## Source credential (REQ-ING-011)

One explicit credential: a cookie file in a read-only secret mount shared by `ingestion-api` and `ingestion-worker` (Netscape or header format, parsed by the adapter). It is rotated by replacing the file, with no rebuild. The database stores only status and expiry (`credential_status`); the console shows `valid`, `expiring` (3 days before `expires_at`, provisional), `expired` or `missing`. The cookie is sent on GETs only to allow-listed hosts and never appears in argv, logs, a response, the database or the browser. A probe job (`check_credential`, daily and on `POST /credential/check`) issues one authenticated GET. State machine: [state machines](../state-machines.md) section 8.

## Scrape cache and resume

Pages are keyed by `(request_id, url_key)` and reused on retry; a changed `sha256` for the same URL within one run is recorded, not overwritten. Reprocessing runs on the cache while it exists (30 days at most); afterwards the request is re-scraped. Raw pages are third-party content: they stay on the ingestion volume, are never committed and never served.

## Locked chapters (the legacy "mark complete" problem)

Some chapters render only after earlier chapters were marked complete on the source site; the legacy code submitted a form to do that. New behaviour:

1. Detect lock placeholders (adapter markers) and record `leaf_state = locked`.
2. Never change source state. The request proceeds with what exists and raises a `LockedSource` review item when any TOC leaf is locked; it is not built until resolved.
3. Resolution paths: a credential whose account has the chapters unlocked, a sanctioned export or API from the source (to be agreed with the source, OPEN-1), or accepting that the book cannot be created yet. There is no upload path (D-42).

## Completeness evidence (REQ-ING-018)

```
expected_leaves = every leaf in every TOC page (all pages; count cross-checked with the declared page count)
fetched_leaves  = leaves with HTTP 200 and non-chrome body
empty_at_source = leaves with HTTP 200 and chrome-only body, with the page hash as evidence
missing         = expected - fetched - empty_at_source   // must be empty to proceed
```

The legacy "pin the last chapter title" workaround is replaced by a general check: the last TOC leaf and the declared TOC page count must both match the fetched set. A bot-block page served with status 200 (sentinel title) is a page error, not content, and a placeholder is not counted as fetched.

## Images and covers (REQ-ING-027)

Images referenced by pages and the cover image are fetched in the same scrape with the same allow-list, GET only; the type is validated by magic bytes and size, and a missing image is a validation issue, not a silent drop.

## Drift detection

`StructureFingerprint` is the hash of the sorted CSS-class tokens and landmark paths the adapter relies on (TOC container, entry-content, pagination controls). A change from the last known good raises a `SourceDrift` review item and holds new scrape jobs of that adapter (running ones finish) instead of failing every book. A canary fixture per structure shape must pass before the hold lifts.

## Adapter tests

Fixture-based (synthetic or operator-owned pages kept outside git, never third-party book text in the repository): listing, paginated TOC, lesson and topic pages, locked placeholder, empty-at-source, cover, plus the fault set (404, 5xx, timeout, truncation, redirect loop, 429, 200 sentinel). See [test plan](../test-plan.md) TST-ING-038, 042.
