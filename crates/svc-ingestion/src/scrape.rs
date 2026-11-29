//! The `scrape` executor (acquisition README): reads the landing page, the contents pages and
//! every chapter page of one request through the injected GET-only client, keeps each body in
//! the scrape cache, records it in `scrape_pages`, and writes `manifest.json` for `curate`.
//!
//! A retry reuses what the cache holds: a page with a row and a file is not fetched again, so
//! the cursor is only progress for the console. The cancel flag is read before every fetch,
//! and the lease is extended after every page. A leaf the source does not have (404, 410) is
//! recorded `unreachable`, a placeholder `locked`, a page with no content `empty_at_source`;
//! none of them stops the job, `curate` turns them into review items. A credential problem,
//! including a block page served with status 200, parks the request.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use contracts_ids::BookId;
use domain_compose::{LeafState, Manifest, PageEntry};
use domain_document::SourceRef;
use domain_structure::{TocEntry, TocRules, build_type_a};
use platform_time::Clock;
use sqlx::PgPool;
use uuid::Uuid;

use crate::manifest::{self, MAX_ENTRIES};
use crate::queue::{Job, JobError, Kind};
use crate::retry::ErrorClass;
use crate::scrape_adapter::{PageClass, SourceAdapter};
use crate::scrape_cache::{
    PageRow, dir, load_pages, read_body, save_page, write_body, write_named,
};
use crate::scrape_client::{Fetched, MAX_PAGE_BYTES, SourceClient, Verdict, fault_error, judge};
use crate::steps::Advance;
use crate::worker::{Context, Executor, Outcome, Running};

/// Most chapter pages one book may have (acquisition README, "Bounds").
const MAX_PAGES: usize = 5_000;

pub struct Scrape {
    pub pool: PgPool,
    /// The ingestion data directory: `scrape/<request>/` is written.
    pub root: PathBuf,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub client: Arc<dyn SourceClient>,
    pub adapter: Arc<dyn SourceAdapter>,
    /// Which contents entries are chapters; the same rules `curate` builds the tree with.
    pub toc: TocRules,
    /// The pause between two fetches (`page_delay_ms`).
    pub page_delay: Duration,
}

fn failed(class: ErrorClass, code: &str) -> Outcome {
    Outcome::Failed(JobError {
        class,
        code: code.to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    })
}

/// One run of the job: its request, the source's origin, what the cache holds, and how many
/// pages this run fetched.
struct Run<'a> {
    request: Uuid,
    origin: String,
    /// The path of the landing page.
    landing: String,
    rows: BTreeMap<String, PageRow>,
    fetched: usize,
    context: &'a Context,
}

/// A page the run has: its text (empty for a page the source does not have) and its state.
struct Got {
    row: PageRow,
    text: String,
}

/// `https://host` and `/path/` of a request's source key.
fn split_key(url_key: &str) -> Option<(String, String)> {
    let rest = url_key.strip_prefix("https://")?;
    let at = rest.find('/')?;
    Some((format!("https://{}", &rest[..at]), rest[at..].to_owned()))
}

fn state_of(class: PageClass) -> Option<LeafState> {
    match class {
        PageClass::Text => Some(LeafState::Text),
        PageClass::Empty => Some(LeafState::EmptyAtSource),
        PageClass::Locked => Some(LeafState::Locked),
        PageClass::BotBlock => None,
    }
}

impl Run<'_> {
    /// Stops the run when the job was asked to cancel or lost its lease.
    async fn alive(&self) -> Result<(), Outcome> {
        match self.context.cancel_requested().await {
            Ok(false) => Ok(()),
            Ok(true) | Err(_) => Err(Outcome::Cancelled),
        }
    }

    async fn beat(&self) -> Result<(), Outcome> {
        let cursor = serde_json::json!({ "fetched": self.fetched });
        match self.context.heartbeat(Some(cursor)).await {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(Outcome::Cancelled),
        }
    }
}

/// The page a run asks for: its path on the source and what kind of page it is.
#[derive(Clone, Copy)]
struct Want<'a> {
    path: &'a str,
    kind: &'static str,
}

/// The state a judged answer gives a page, or the outcome that stops the job.
fn decide(
    adapter: &dyn SourceAdapter,
    kind: &str,
    fetched: &Fetched,
) -> Result<LeafState, Outcome> {
    match judge(fetched) {
        Verdict::Stop(error) => Err(Outcome::Failed(error)),
        Verdict::Gone => gone(kind),
        Verdict::Page => {
            let text = String::from_utf8_lossy(&fetched.body);
            state_of(adapter.classify(&text))
                .ok_or_else(|| failed(ErrorClass::AuthRequired, "bot_block"))
        }
    }
}

/// A chapter the source does not have is recorded; any other missing page ends the job.
fn gone(kind: &str) -> Result<LeafState, Outcome> {
    if kind == "lesson" {
        Ok(LeafState::Unreachable)
    } else {
        Err(failed(ErrorClass::Permanent, "source_not_found"))
    }
}

/// The bytes a page keeps: nothing for a page the source does not have.
fn body_of(fetched: &Fetched, state: LeafState) -> &[u8] {
    match state {
        LeafState::Unreachable => &[],
        LeafState::Text | LeafState::EmptyAtSource | LeafState::Locked => &fetched.body,
    }
}

impl Scrape {
    fn cached(&self, run: &Run<'_>, path: &str) -> Option<Got> {
        let row = run.rows.get(path)?;
        let bytes = read_body(
            &self.root,
            run.request,
            (&row.sha256, MAX_PAGE_BYTES as u64),
        )?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Some(Got {
            row: row.clone(),
            text,
        })
    }

    /// The pause before a fetch: none before the run's first.
    fn pause(&self, run: &Run<'_>) -> Duration {
        self.page_delay * u32::from(run.fetched > 0)
    }

    async fn fetch(&self, run: &mut Run<'_>, path: &str) -> Result<Fetched, Outcome> {
        run.alive().await?;
        tokio::time::sleep(self.pause(run)).await;
        let url = format!("{}{path}", run.origin);
        let fetched = self.client.get(&url).await;
        run.fetched += 1;
        fetched.map_err(|fault| Outcome::Failed(fault_error(fault)))
    }

    async fn keep(
        &self,
        run: &mut Run<'_>,
        (want, fetched, state): (Want<'_>, &Fetched, LeafState),
    ) -> Result<Got, Outcome> {
        let body = body_of(fetched, state);
        let hash = write_body(&self.root, run.request, body)
            .map_err(|_| failed(ErrorClass::Retryable, "cache_write_failed"))?;
        let row = PageRow {
            url_key: want.path.to_owned(),
            kind: want.kind,
            http_status: i32::from(fetched.status),
            sha256: hash,
            size_bytes: i64::try_from(body.len()).unwrap_or(i64::MAX),
            state,
        };
        let at = self.clock.now();
        save_page(&self.pool, (run.request, at), &row)
            .await
            .map_err(|_| failed(ErrorClass::Retryable, "scrape_row_failed"))?;
        run.rows.insert(want.path.to_owned(), row.clone());
        run.beat().await?;
        Ok(Got {
            row,
            text: String::from_utf8_lossy(body).into_owned(),
        })
    }

    async fn fresh(&self, run: &mut Run<'_>, want: Want<'_>) -> Result<Got, Outcome> {
        let fetched = self.fetch(run, want.path).await?;
        let state = decide(&*self.adapter, want.kind, &fetched)?;
        self.keep(run, (want, &fetched, state)).await
    }

    /// One page: from the cache when it has it, else fetched, judged and kept.
    async fn page(&self, run: &mut Run<'_>, want: Want<'_>) -> Result<Got, Outcome> {
        match self.cached(run, want.path) {
            Some(got) => Ok(got),
            None => self.fresh(run, want).await,
        }
    }
}

fn entry_of(got: &Got) -> PageEntry {
    PageEntry {
        url_key: got.row.url_key.clone(),
        sha256: got.row.sha256.clone(),
        state: got.row.state,
    }
}

/// The contents of the landing page and every contents page after it.
async fn contents(
    scrape: &Scrape,
    run: &mut Run<'_>,
    landing: &Got,
) -> Result<Vec<TocEntry>, Outcome> {
    let layout = |_| failed(ErrorClass::Permanent, "layout_changed");
    let mut entries = scrape.adapter.toc_entries(&landing.text).map_err(layout)?;
    for path in scrape.adapter.toc_pages(&landing.text).map_err(layout)? {
        let want = Want {
            path: &path,
            kind: "toc",
        };
        let got = scrape.page(run, want).await?;
        entries.extend(scrape.adapter.toc_entries(&got.text).map_err(layout)?);
    }
    Ok(entries)
}

/// The paths of the entries that are chapters, in reading order.
fn chapter_paths(book: BookId, entries: &[TocEntry], rules: &TocRules) -> Vec<String> {
    let built = build_type_a(book, entries, rules);
    let nodes = built.tree.nodes();
    let paths = nodes.iter().filter_map(|(_, node)| match &node.source {
        SourceRef::Toc { path } => Some(path.clone()),
        SourceRef::Inferred { .. } => None,
    });
    paths.collect()
}

async fn chapters(
    scrape: &Scrape,
    run: &mut Run<'_>,
    paths: &[String],
) -> Result<Vec<PageEntry>, Outcome> {
    let mut pages = Vec::with_capacity(paths.len());
    for path in paths {
        let want = Want {
            path,
            kind: "lesson",
        };
        let got = scrape.page(run, want).await?;
        pages.push(entry_of(&got));
    }
    Ok(pages)
}

impl Scrape {
    async fn load(&self, request: Uuid) -> Result<(String, Uuid), Outcome> {
        let row: Option<(String, Uuid)> =
            sqlx::query_as("select url_key, book_id from requests where id = $1")
                .bind(request)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| failed(ErrorClass::Retryable, "request_read_failed"))?;
        row.ok_or_else(|| failed(ErrorClass::Permanent, "no_request"))
    }

    /// The run of a job: its request's source, and what the cache already holds.
    async fn begin<'a>(
        &self,
        job: &Job,
        context: &'a Context,
    ) -> Result<(Run<'a>, BookId), Outcome> {
        let request = job
            .request_id
            .ok_or_else(|| failed(ErrorClass::Permanent, "no_request"))?;
        let (url_key, book) = self.load(request).await?;
        let (origin, landing) =
            split_key(&url_key).ok_or_else(|| failed(ErrorClass::Permanent, "bad_source_key"))?;
        let rows = load_pages(&self.pool, request)
            .await
            .map_err(|_| failed(ErrorClass::Retryable, "scrape_row_failed"))?;
        let rows = rows.into_iter().map(|r| (r.url_key.clone(), r)).collect();
        let run = Run {
            request,
            origin,
            landing,
            rows,
            fetched: 0,
            context,
        };
        Ok((run, BookId::from_uuid(book)))
    }

    async fn scrape(&self, job: &Job, context: &Context) -> Result<Advance, Outcome> {
        let (mut run, book) = self.begin(job, context).await?;
        let landing_path = run.landing.clone();
        let want = Want {
            path: &landing_path,
            kind: "landing",
        };
        let landing = self.page(&mut run, want).await?;
        let toc = contents(self, &mut run, &landing).await?;
        let paths = self.chapters_of(book, &toc)?;
        let pages = chapters(self, &mut run, &paths).await?;
        let hints = self.adapter.hints(&landing.text);
        let landing = entry_of(&landing);
        let manifest = Manifest {
            book,
            landing,
            toc,
            pages,
            hints,
        };
        self.finish(run.request, &manifest)?;
        Ok(Advance::Next(Kind::Curate))
    }

    /// The chapter paths, within the bounds of one book.
    fn chapters_of(&self, book: BookId, toc: &[TocEntry]) -> Result<Vec<String>, Outcome> {
        let paths = chapter_paths(book, toc, &self.toc);
        let within = paths.len() <= MAX_PAGES && toc.len() <= MAX_ENTRIES;
        within
            .then_some(paths)
            .ok_or_else(|| failed(ErrorClass::Permanent, "too_many_pages"))
    }

    fn finish(&self, request: Uuid, manifest: &Manifest) -> Result<(), Outcome> {
        let bytes = manifest::render(manifest);
        write_named(&dir(&self.root, request), "manifest.json", &bytes)
            .map_err(|_| failed(ErrorClass::Retryable, "manifest_write_failed"))
    }
}

impl Scrape {
    async fn settled(&self, job: &Job, context: &Context) -> Outcome {
        let done = self.scrape(job, context).await;
        done.map_or_else(|outcome| outcome, Outcome::Finished)
    }
}

impl Executor for Scrape {
    fn run<'a>(&'a self, job: &'a Job, context: &'a Context) -> Running<'a> {
        Box::pin(self.settled(job, context))
    }
}
