//! The curate executor through the worker, against a real Postgres (gate Q4): a cache on disk,
//! a ruleset directory, the scrape step scripted, the curate step real.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use platform_testkit::{FakeClock, TestDatabase};
use platform_time::Instant;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::curate::Curate;
use svc_ingestion::queue::{Job, Kind};
use svc_ingestion::requests::{NewRequest, Source, create};
use svc_ingestion::ruleset::load;
use svc_ingestion::steps::Advance;
use svc_ingestion::worker::{Context, Executor, Outcome, Running, Worked, Worker, work_once};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const START: i64 = 1_800_000_000;
static NEXT: AtomicU64 = AtomicU64::new(7000);

/// A scrape step that always succeeds and hands over to curate.
struct Scrape;

impl Executor for Scrape {
    fn run<'a>(&'a self, _job: &'a Job, _context: &'a Context) -> Running<'a> {
        Box::pin(std::future::ready(Outcome::Finished(Advance::Next(
            Kind::Curate,
        ))))
    }
}

fn request_id() -> Uuid {
    Uuid::from_u128(1)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn sha(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

const LEXICONS: [(&str, &str); 21] = [
    ("dedication_markers", "উৎসর্গ\n"),
    ("info_keys", "লেখক\n"),
    ("front_headings", "ভূমিকা\n"),
    ("back_headings", "লেখক পরিচিতি\n"),
    ("chrome_phrases", "শেয়ার করুন\n"),
    ("label_writer", "লেখক\n"),
    ("label_translator", "অনুবাদক\n"),
    ("label_editor", "সম্পাদক\n"),
    ("label_compiler", "সংকলক\n"),
    ("label_adaptation", "রূপান্তর\n"),
    ("label_publisher", "প্রকাশক\n"),
    ("label_edition", "সংস্করণ\n"),
    ("label_first_published", "প্রথম প্রকাশ\n"),
    ("label_original", "মূল\n"),
    ("honorifics", "ডক্টর\n"),
    ("non_person", "প্রকাশনী\n"),
    ("publisher_words", "প্রকাশনী\n"),
    ("address_words", "রোড\n"),
    ("month_2", "ফেব্রুয়ারি\n"),
    ("ordinal_1", "প্রথম\n"),
    ("ordinal_2", "দ্বিতীয়\n"),
];

fn ruleset_dir(root: &Path) -> Result<PathBuf, Failure> {
    let dir = root.join("ruleset");
    fs::create_dir_all(dir.join("lexicons"))?;
    fs::write(
        dir.join("ruleset.json"),
        r#"{"version":"1.0.0","normalizer_version":1,"thresholds":{"min_template_margin":3,"min_chapter_chars":10}}"#,
    )?;
    fs::write(
        dir.join("labels_bn.json"),
        r#"{"contents":"সূচিপত্র","dedication":"উৎসর্গ","book_info":"বই বিষয়ক তথ্য","others":"অন্যান্য"}"#,
    )?;
    fs::write(
        dir.join("labels_en.json"),
        r#"{"contents":"Contents","dedication":"Dedication","book_info":"Book information","others":"Others"}"#,
    )?;
    for (name, text) in LEXICONS {
        fs::write(dir.join("lexicons").join(format!("{name}.txt")), text)?;
    }
    Ok(dir)
}

fn page(body: &str) -> String {
    format!("<html><body><div class=\"entry-content\">{body}</div></body></html>")
}

/// Writes a cache for the request: a landing page, two chapters and the manifest.
fn cache(root: &Path, title: Option<&str>) -> Result<(), Failure> {
    let dir = root.join("scrape").join(request_id().to_string());
    fs::create_dir_all(&dir)?;
    let pages = [
        ("/books/b/", page("<p>লেখক: রহিম করিম</p>")),
        ("/lessons/a/", page("<p>প্রথম অধ্যায়ের লেখা</p>")),
        ("/lessons/b/", page("<p>দ্বিতীয় অধ্যায়ের লেখা</p>")),
    ];
    let mut entries = Vec::new();
    for (key, html) in &pages {
        fs::write(dir.join(sha(html)), html)?;
        entries.push(serde_json::json!({ "url_key": key, "sha256": sha(html), "state": "text" }));
    }
    let toc = serde_json::json!([
        { "path": "/lessons/a/", "title": "এক", "depth": 0 },
        { "path": "/lessons/b/", "title": "দুই", "depth": 0 },
    ]);
    let manifest = serde_json::json!({
        "version": 1,
        "book": Uuid::from_u128(1000).to_string(),
        "landing": entries.first(),
        "toc": toc,
        "pages": entries.get(1..),
        "hints": { "title": title, "author": null },
    });
    fs::write(dir.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

struct Harness {
    worker: Worker,
    pool: PgPool,
}

async fn seed(pool: &PgPool) -> Result<(), Failure> {
    let request = NewRequest {
        id: request_id(),
        source: Source::Url,
        url_key: "https://s/a".to_owned(),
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

async fn harness(name: &str) -> Result<(Harness, PathBuf), Failure> {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("curate-{name}"));
    let _ = fs::remove_dir_all(&root);
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    seed(&pool).await?;
    let clock = Arc::new(FakeClock::at_unix_seconds(START));
    let ids: Arc<dyn Fn() -> Uuid + Send + Sync> =
        Arc::new(|| Uuid::from_u128(u128::from(NEXT.fetch_add(1, Ordering::Relaxed))));
    let curate = Curate {
        pool: pool.clone(),
        root: root.clone(),
        ruleset: Arc::new(load(&ruleset_dir(&root)?)?),
        clock: clock.clone(),
        ids: Arc::clone(&ids),
    };
    let mut executors: HashMap<Kind, Arc<dyn Executor>> = HashMap::new();
    executors.insert(Kind::Scrape, Arc::new(Scrape));
    executors.insert(Kind::Curate, Arc::new(curate));
    let worker = Worker {
        pool: pool.clone(),
        name: "w1".to_owned(),
        lease: Duration::from_secs(120),
        clock,
        ids,
        executors,
    };
    Ok((Harness { worker, pool }, root))
}

async fn scalar(pool: &PgPool, sql: &'static str) -> Result<String, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_clean_book_is_stored_and_goes_to_the_duplicate_check() -> Result<(), Failure> {
    let (h, root) = harness("clean").await?;
    cache(&root, Some("বইয়ের নাম"))?;
    work_once(&h.worker).await?;
    let worked = work_once(&h.worker).await?;
    assert!(matches!(
        worked,
        Worked::Ran {
            kind: Kind::Curate,
            ..
        }
    ));
    let status = scalar(&h.pool, "select validation_status from curated_documents").await?;
    assert_eq!(status, "ready");
    let queued = scalar(&h.pool, "select kind from jobs where state = 'queued'").await?;
    assert_eq!(queued, "duplicate_check");
    let path = scalar(&h.pool, "select doc_path from curated_documents").await?;
    assert!(root.join(path).is_file());
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_book_with_findings_waits_for_a_person() -> Result<(), Failure> {
    let (h, root) = harness("review").await?;
    cache(&root, None)?;
    work_once(&h.worker).await?;
    work_once(&h.worker).await?;
    assert_eq!(
        scalar(&h.pool, "select status from requests").await?,
        "needs_review"
    );
    assert_eq!(
        scalar(&h.pool, "select kind from review_items").await?,
        "LowConfidenceEntity"
    );
    let queued: i64 = sqlx::query_scalar("select count(*) from jobs where state = 'queued'")
        .fetch_one(&h.pool)
        .await?;
    assert_eq!(queued, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_manifest_fails_the_job_with_its_code() -> Result<(), Failure> {
    let (h, _root) = harness("missing").await?;
    work_once(&h.worker).await?;
    work_once(&h.worker).await?;
    let code = scalar(&h.pool, "select error_code from jobs where kind = 'curate'").await?;
    assert_eq!(code, "manifest_missing");
    Ok(())
}
