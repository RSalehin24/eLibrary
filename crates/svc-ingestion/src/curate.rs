//! The `curate` executor (state machines, step table): a pure function of the scrape manifest,
//! the cached pages and the ruleset. It reads the cache, composes the book, reads the facts of
//! the book-information page, validates, writes the curated document file and then its row and
//! review items, and says where the request goes next: `duplicate_check` when nothing needs a
//! person, `needs_review` otherwise. Running it twice leaves one document (the store is
//! idempotent by hash).

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use domain_classify::{BackLexicons, Lexicons, Params};
use domain_compose::{ComposeError, Rules, Status, compose, facts_of, validate};
use domain_document::Confidence;
use domain_parse::ExtractRules;
use domain_structure::{TocRules, TypeBRules};
use domain_text::DisplayText;
use platform_time::Clock;
use sqlx::PgPool;
use uuid::Uuid;

use crate::curated::{Curated, write};
use crate::curated_store::{Finding, NewDocument, store};
use crate::manifest::{self, MAX_BYTES};
use crate::queue::{Job, JobError, Kind};
use crate::retry::ErrorClass;
use crate::ruleset::Ruleset;
use crate::steps::Advance;
use crate::worker::{Context, Executor, Outcome, Running};

/// Largest page file read (acquisition README: 5 MiB per page).
const MAX_PAGE_BYTES: u64 = 5 * 1024 * 1024;

pub struct Curate {
    pub pool: PgPool,
    /// The ingestion data directory: `scrape/<request>/` is read, `docs/<request>/` is written.
    pub root: PathBuf,
    pub ruleset: Arc<Ruleset>,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub ids: Arc<dyn Fn() -> Uuid + Send + Sync>,
}

fn error(class: ErrorClass, code: &str) -> Outcome {
    Outcome::Failed(JobError {
        class,
        code: code.to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    })
}

/// What a finished curation holds before it is stored.
struct Prepared {
    curated: Curated,
    status: Status,
    findings: Vec<Finding>,
    ruleset_hash: String,
    doc_path: String,
}

fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Reads at most `limit` bytes; `None` when the file is missing or larger.
fn read_capped(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn unnamed(index: usize, total: usize) -> DisplayText {
    if total <= 1 {
        DisplayText::new("অন্যান্য")
    } else {
        DisplayText::new(&format!("অন্যান্য {}", index + 1))
    }
}

/// The source adapter's rules (acquisition README, structure README rule 2): chapters are
/// `/lessons/` and `/topic/` pages, `/books/` links are cross-references, the content is in the
/// element with class `entry-content`. The chrome classes are not known yet (no fixtures).
fn rules_for<'a>(
    ruleset: &Ruleset,
    label: &'a dyn Fn(usize, usize) -> DisplayText,
) -> Result<(Rules<'a>, domain_compose::EntityRules), &'static str> {
    let front: Lexicons = ruleset.front().map_err(|_| "ruleset_invalid")?;
    let back: BackLexicons = ruleset.back().map_err(|_| "ruleset_invalid")?;
    let entities = ruleset.entity_rules().map_err(|_| "ruleset_invalid")?;
    let sure = Confidence::new(1.0).ok_or("internal_error")?;
    let rules = Rules {
        type_b: TypeBRules::default(),
        toc: TocRules {
            chapter_prefixes: vec!["/lessons/".to_owned(), "/topic/".to_owned()],
            cross_reference_prefixes: vec!["/books/".to_owned()],
        },
        extract: ExtractRules {
            content_class: Some("entry-content".to_owned()),
            chrome_classes: Vec::new(),
        },
        front,
        back,
        params: Params::default(),
        unnamed_back: label,
        back_confidence: sure,
    };
    Ok((rules, entities))
}

fn compose_code(error: &ComposeError) -> &'static str {
    match error {
        ComposeError::NoContents => "no_contents",
        ComposeError::NoTitle => "no_title",
        ComposeError::NoBody => "no_body",
        ComposeError::Ambiguous(_) => "ambiguous_structure",
        ComposeError::LandingUnavailable(_) => "landing_unavailable",
        ComposeError::Classify(_) => "classify_failed",
        ComposeError::Ledger(_) | ComposeError::Conservation(_) => "conservation_failed",
    }
}

fn read_manifest(cache: &Path) -> Result<domain_compose::Manifest, &'static str> {
    let bytes =
        read_capped(&cache.join("manifest.json"), MAX_BYTES as u64).ok_or("manifest_missing")?;
    manifest::parse(&bytes).map_err(|_| "manifest_invalid")
}

fn finding_of(f: &domain_compose::Finding) -> Finding {
    Finding {
        code: f.code.to_owned(),
        kind: format!("{:?}", f.review),
        subject: f.subject.clone(),
    }
}

fn prepare(root: &Path, request: Uuid, ruleset: &Ruleset) -> Result<Prepared, &'static str> {
    let cache = root.join("scrape").join(request.to_string());
    let manifest = read_manifest(&cache)?;
    let label: &dyn Fn(usize, usize) -> DisplayText = &unnamed;
    let (rules, entities) = rules_for(ruleset, label)?;
    let mut load = |entry: &domain_compose::PageEntry| {
        let named = is_hash(&entry.sha256).then(|| cache.join(&entry.sha256))?;
        let bytes = read_capped(&named, MAX_PAGE_BYTES)?;
        String::from_utf8(bytes).ok()
    };
    let composed = compose(&manifest, &rules, &mut load).map_err(|e| compose_code(&e))?;
    let facts = facts_of(&composed, &entities);
    let verdict = validate(&composed, &facts, manifest.hints.title.is_some());
    let curated = write(
        &composed,
        (&facts, &verdict, &manifest.hints),
        &ruleset.hash,
    )
    .map_err(|_| "document_too_deep")?;
    let doc_path = format!("docs/{request}/{}.json", curated.hash);
    save(&root.join(&doc_path), &curated.bytes).map_err(|()| "document_write_failed")?;
    Ok(Prepared {
        curated,
        status: verdict.status,
        findings: verdict.findings.iter().map(finding_of).collect(),
        ruleset_hash: ruleset.hash.clone(),
        doc_path,
    })
}

/// Writes the file to a temporary name and renames it, so a reader never sees half of it.
fn save(path: &Path, bytes: &[u8]) -> Result<(), ()> {
    let dir = path.parent().ok_or(())?;
    fs::create_dir_all(dir).map_err(|_| ())?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes).map_err(|_| ())?;
    fs::rename(&temp, path).map_err(|_| ())
}

impl Curate {
    async fn prepared(&self, request: Uuid) -> Result<Prepared, Outcome> {
        let (root, ruleset) = (self.root.clone(), Arc::clone(&self.ruleset));
        let work = tokio::task::spawn_blocking(move || prepare(&root, request, &ruleset)).await;
        match work {
            Ok(done) => done.map_err(|code| error(ErrorClass::Permanent, code)),
            Err(_) => Err(error(ErrorClass::Retryable, "worker_panicked")),
        }
    }

    async fn stored(&self, request: Uuid, prepared: &Prepared) -> Outcome {
        let status = match prepared.status {
            Status::Ready => "ready",
            Status::NeedsReview => "needs_review",
        };
        let new = NewDocument {
            id: (self.ids)(),
            request_id: request,
            path: &prepared.doc_path,
            hash: &prepared.curated.hash,
            ruleset_hash: &prepared.ruleset_hash,
            status,
            findings: &prepared.findings,
            at: self.clock.now(),
        };
        match store(&self.pool, &new, &*self.ids).await {
            Err(_) => error(ErrorClass::Retryable, "store_failed"),
            Ok(_) => Outcome::Finished(next_step(prepared.status)),
        }
    }

    async fn run_request(&self, request: Uuid) -> Outcome {
        match self.prepared(request).await {
            Ok(prepared) => self.stored(request, &prepared).await,
            Err(outcome) => outcome,
        }
    }

    async fn curate(&self, job: &Job) -> Outcome {
        match job.request_id {
            Some(request) => self.run_request(request).await,
            None => error(ErrorClass::Permanent, "no_request"),
        }
    }
}

fn next_step(status: Status) -> Advance {
    match status {
        Status::Ready => Advance::Next(Kind::DuplicateCheck),
        Status::NeedsReview => Advance::NeedsReview,
    }
}

impl Executor for Curate {
    fn run<'a>(&'a self, job: &'a Job, _context: &'a Context) -> Running<'a> {
        Box::pin(self.curate(job))
    }
}
