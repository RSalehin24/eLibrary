//! The scrape executor through the worker against a real Postgres (gate Q4): a fake GET-only
//! client serving scripted pages, a fake adapter reading simple markers, a real cache on disk.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain_classify::Hints;
use domain_structure::{TocEntry, TocRules};
use domain_text::DisplayText;
use platform_testkit::{FakeClock, TestDatabase};
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::manifest;
use svc_ingestion::queue::Kind;
use svc_ingestion::requests::{NewRequest, Source, create};
use svc_ingestion::scrape::Scrape;
use svc_ingestion::scrape_adapter::{AdapterError, PageClass, SourceAdapter};
use svc_ingestion::scrape_client::{Fault, Fetched, Getting, SourceClient};
use svc_ingestion::worker::{Executor, Worked, Worker, work_once};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const START: i64 = 1_800_000_000;
const HOST: &str = "https://books.example";

/// Serves scripted answers and remembers every address it was asked for.
#[derive(Default)]
struct Source_ {
    answers: Mutex<HashMap<String, Result<Fetched, Fault>>>,
    asked: Mutex<Vec<String>>,
    on_first_get: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Source_ {
    fn put(&self, path: &str, answer: Result<Fetched, Fault>) {
        let url = format!("{HOST}{path}");
        self.answers
            .lock()
            .map(|mut all| all.insert(url, answer))
            .ok();
    }

    fn serve(&self, path: &str, (status, body): (u16, &str)) {
        let fetched = Fetched {
            status,
            body: body.as_bytes().to_vec(),
            retry_after: None,
        };
        self.put(path, Ok(fetched));
    }

    fn fail(&self, path: &str, fault: Fault) {
        self.put(path, Err(fault));
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().map_or_else(|_| Vec::new(), |a| a.clone())
    }

    fn remember(&self, url: &str) {
        self.asked.lock().map(|mut a| a.push(url.to_owned())).ok();
        let hook = self.on_first_get.lock().ok().and_then(|mut h| h.take());
        let () = hook.as_ref().map_or((), |run| run());
    }

    fn answer(&self, url: &str) -> Result<Fetched, Fault> {
        let all = self.answers.lock().ok();
        all.and_then(|all| all.get(url).cloned())
            .unwrap_or(Err(Fault::Network))
    }
}

struct Client(Arc<Source_>);

impl SourceClient for Client {
    fn get<'a>(&'a self, url: &'a str) -> Getting<'a> {
        self.0.remember(url);
        Box::pin(std::future::ready(self.0.answer(url)))
    }
}

fn entry_of(line: &str) -> Option<TocEntry> {
    let (path, title) = line.split_once('|')?;
    Some(TocEntry {
        path: path.to_owned(),
        title: DisplayText::new(title),
        depth: 0,
    })
}

/// Reads `toc:<path>|<title>` lines and the markers LOCKED, EMPTY and BLOCK.
struct Lines;

impl SourceAdapter for Lines {
    fn toc_pages(&self, _landing: &str) -> Result<Vec<String>, AdapterError> {
        Ok(Vec::new())
    }

    fn toc_entries(&self, page: &str) -> Result<Vec<TocEntry>, AdapterError> {
        let entries = page.lines().filter_map(|l| l.strip_prefix("toc:"));
        Ok(entries.filter_map(entry_of).collect())
    }

    fn classify(&self, page: &str) -> PageClass {
        [
            ("BLOCK", PageClass::BotBlock),
            ("LOCKED", PageClass::Locked),
            ("EMPTY", PageClass::Empty),
        ]
        .into_iter()
        .find(|(marker, _)| page.contains(marker))
        .map_or(PageClass::Text, |(_, class)| class)
    }

    fn hints(&self, landing: &str) -> Hints {
        let title = landing.lines().find_map(|l| l.strip_prefix("title:"));
        Hints {
            title: title.map(DisplayText::new),
            author: None,
        }
    }
}

const LANDING: &str = "title:বইয়ের নাম\ntoc:/lessons/a/|এক\ntoc:/lessons/b/|দুই\n";

fn full(source: &Source_) {
    source.serve("/books/b/", (200, LANDING));
    source.serve("/lessons/a/", (200, "প্রথম অধ্যায়"));
    source.serve("/lessons/b/", (200, "দ্বিতীয় অধ্যায়"));
}

struct Harness {
    worker: Worker,
    pool: PgPool,
    root: PathBuf,
    clock: Arc<FakeClock>,
}

async fn seed(pool: &PgPool) -> Result<(), Failure> {
    let request = NewRequest {
        id: Uuid::from_u128(1),
        source: Source::Url,
        url_key: format!("{HOST}/books/b/"),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: Uuid::from_u128(1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (Uuid::from_u128(2000), 3),
    };
    let now = Instant::from_unix_seconds(START).ok_or("time")?;
    create(&mut *pool.acquire().await?, now, &request).await?;
    Ok(())
}

fn scrape_with(
    (pool, root): (&PgPool, &Path),
    source: &Arc<Source_>,
    clock: &Arc<FakeClock>,
) -> Scrape {
    Scrape {
        pool: pool.clone(),
        root: root.to_path_buf(),
        clock: clock.clone(),
        client: Arc::new(Client(Arc::clone(source))),
        adapter: Arc::new(Lines),
        toc: TocRules {
            chapter_prefixes: vec!["/lessons/".to_owned()],
            cross_reference_prefixes: Vec::new(),
        },
        page_delay: Duration::ZERO,
    }
}

async fn harness(name: &str, source: &Arc<Source_>) -> Result<Harness, Failure> {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("scrape-{name}"));
    let _ = fs::remove_dir_all(&root);
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    seed(&pool).await?;
    let clock = Arc::new(FakeClock::at_unix_seconds(START));
    let scrape = scrape_with((&pool, &root), source, &clock);
    let executors: HashMap<Kind, Arc<dyn Executor>> =
        HashMap::from([(Kind::Scrape, Arc::new(scrape) as _)]);
    let worker = Worker {
        pool: pool.clone(),
        name: "w1".to_owned(),
        lease: Duration::from_secs(120),
        clock: clock.clone(),
        ids: Arc::new(Uuid::now_v7),
        executors,
    };
    Ok(Harness {
        worker,
        pool,
        root,
        clock,
    })
}

async fn scalar(pool: &PgPool, sql: &'static str) -> Result<String, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

fn cache_dir(h: &Harness) -> PathBuf {
    h.root.join("scrape").join(Uuid::from_u128(1).to_string())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_book_is_fetched_in_order_with_get_only() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    full(&source);
    let h = harness("happy", &source).await?;
    let worked = work_once(&h.worker).await?;
    assert!(matches!(
        worked,
        Worked::Ran {
            kind: Kind::Scrape,
            ..
        }
    ));
    let want = ["/books/b/", "/lessons/a/", "/lessons/b/"].map(|p| format!("{HOST}{p}"));
    assert_eq!(source.asked(), want);
    assert_eq!(
        scalar(&h.pool, "select count(*)::text from scrape_pages").await?,
        "3"
    );
    assert_eq!(
        scalar(&h.pool, "select kind from jobs where state = 'queued'").await?,
        "curate"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_manifest_describes_the_cache_curate_reads() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    full(&source);
    let h = harness("manifest", &source).await?;
    work_once(&h.worker).await?;
    let bytes = fs::read(cache_dir(&h).join("manifest.json"))?;
    let parsed = manifest::parse(&bytes)?;
    assert_eq!((parsed.toc.len(), parsed.pages.len()), (2, 2));
    assert_eq!(parsed.landing.url_key, "/books/b/");
    assert_eq!(parsed.hints.title, Some(DisplayText::new("বইয়ের নাম")));
    assert!(cache_dir(&h).join(&parsed.landing.sha256).is_file());
    assert_eq!(
        manifest::render(&parsed),
        bytes,
        "the file is what render writes"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retry_reuses_the_pages_it_already_has() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    source.serve("/books/b/", (200, LANDING));
    source.serve("/lessons/a/", (200, "প্রথম অধ্যায়"));
    source.serve("/lessons/b/", (503, ""));
    let h = harness("resume", &source).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select state from jobs").await?,
        "queued",
        "requeued"
    );
    assert_eq!(
        scalar(&h.pool, "select count(*)::text from scrape_pages").await?,
        "2"
    );
    source.serve("/lessons/b/", (200, "দ্বিতীয় অধ্যায়"));
    h.clock.advance(Duration::from_secs(3600));
    work_once(&h.worker).await?;
    let asked = source.asked();
    assert_eq!(
        asked.len(),
        4,
        "only the missing page was fetched again: {asked:?}"
    );
    assert_eq!(asked.last(), Some(&format!("{HOST}/lessons/b/")));
    assert!(cache_dir(&h).join("manifest.json").is_file());
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn leaves_the_source_lacks_or_locks_or_empties_are_recorded_not_fatal() -> Result<(), Failure>
{
    let source = Arc::new(Source_::default());
    let landing = "toc:/lessons/a/|এক\ntoc:/lessons/b/|দুই\ntoc:/lessons/c/|তিন\n";
    source.serve("/books/b/", (200, landing));
    source.serve("/lessons/a/", (404, ""));
    source.serve("/lessons/b/", (200, "LOCKED"));
    source.serve("/lessons/c/", (200, "EMPTY"));
    let h = harness("states", &source).await?;
    work_once(&h.worker).await?;
    let states = scalar(
        &h.pool,
        "select string_agg(url_key || '=' || leaf_state, ',' order by url_key) from scrape_pages where kind = 'lesson'",
    )
    .await?;
    assert_eq!(
        states,
        "/lessons/a/=unreachable,/lessons/b/=locked,/lessons/c/=empty_at_source"
    );
    assert_eq!(
        scalar(&h.pool, "select kind from jobs where state = 'queued'").await?,
        "curate"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_rejected_credential_or_a_block_page_parks_the_request() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    source.serve("/books/b/", (403, ""));
    let h = harness("auth", &source).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select status from requests").await?,
        "awaiting_credential"
    );
    assert_eq!(
        scalar(&h.pool, "select error_class from jobs").await?,
        "auth_required"
    );
    let blocked = Arc::new(Source_::default());
    blocked.serve("/books/b/", (200, "BLOCK"));
    let h = harness("block", &blocked).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select last_error_code from requests").await?,
        "bot_block"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_landing_page_and_a_faulty_network_are_typed() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    source.serve("/books/b/", (404, ""));
    let h = harness("gone", &source).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select status from requests").await?,
        "failed"
    );
    assert_eq!(
        scalar(&h.pool, "select error_code from jobs").await?,
        "source_not_found"
    );
    let flaky = Arc::new(Source_::default());
    flaky.fail("/books/b/", Fault::Timeout);
    let h = harness("timeout", &flaky).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select error_code from jobs").await?,
        "source_timeout"
    );
    assert_eq!(scalar(&h.pool, "select state from jobs").await?, "queued");
    Ok(())
}

async fn raise_flag(pool: PgPool) {
    let _ = sqlx::query("update jobs set cancel_requested = true")
        .execute(&pool)
        .await;
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_cancel_flag_stops_the_job_before_the_next_fetch() -> Result<(), Failure> {
    let source = Arc::new(Source_::default());
    full(&source);
    let h = harness("cancel", &source).await?;
    let pool = h.pool.clone();
    let flag: Box<dyn Fn() + Send> = Box::new(move || drop(tokio::spawn(raise_flag(pool.clone()))));
    source
        .on_first_get
        .lock()
        .map(|mut hook| hook.replace(flag))
        .ok();
    work_once(&h.worker).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        scalar(&h.pool, "select state from jobs").await?,
        "cancelled"
    );
    assert_eq!(
        scalar(&h.pool, "select status from requests").await?,
        "cancelled"
    );
    assert!(source.asked().len() < 3);
    Ok(())
}
