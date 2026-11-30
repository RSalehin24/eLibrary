//! The curated document: deterministic bytes, a stable hash and the expected content.

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_classify::{BackLexicons, Hints, Lexicons, Params};
use domain_compose::{
    BookFacts, Composed, LeafState, Manifest, PageEntry, Rules, compose, validate,
};
use domain_document::Confidence;
use domain_parse::ExtractRules;
use domain_ruleset::Lexicon;
use domain_structure::{TocEntry, TocRules, TypeBRules};
use domain_text::DisplayText;
use serde_json::Value;
use svc_ingestion::build_package::{BuildFailure, Params as BuildParams, build};
use svc_ingestion::curated::write;
use svc_ingestion::curated_read::{ReadError, read};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn lex(text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse("t", text).map_err(|e| format!("{e:?}").into())
}

fn others(i: usize, n: usize) -> DisplayText {
    DisplayText::new(&format!("অন্যান্য {}/{}", i + 1, n))
}

fn rules(unnamed: &dyn Fn(usize, usize) -> DisplayText) -> Result<Rules<'_>, Failure> {
    Ok(Rules {
        type_b: TypeBRules::default(),
        toc: TocRules {
            chapter_prefixes: vec!["/lessons/".to_owned()],
            cross_reference_prefixes: Vec::new(),
        },
        extract: ExtractRules {
            content_class: Some("entry-content".to_owned()),
            chrome_classes: Vec::new(),
        },
        front: Lexicons {
            dedication_markers: lex("উৎসর্গ\n")?,
            info_keys: lex("লেখক\n")?,
            front_headings: lex("ভূমিকা\n")?,
            chrome_phrases: lex("শেয়ার করুন\n")?,
        },
        back: BackLexicons {
            back_headings: lex("লেখক পরিচিতি\n")?,
            chrome_phrases: lex("শেয়ার করুন\n")?,
        },
        params: Params::default(),
        unnamed_back: unnamed,
        back_confidence: Confidence::new(1.0).ok_or("c")?,
    })
}

fn composed(chapter: &str) -> Result<Composed, Failure> {
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let entry = |p: &str| PageEntry {
        url_key: p.to_owned(),
        sha256: "h".to_owned(),
        state: LeafState::Text,
    };
    let manifest = Manifest {
        book: BookId::from_uuid(Uuid::from_u128(5)),
        landing: entry("/books/b/"),
        toc: vec![TocEntry {
            path: "/lessons/a/".to_owned(),
            title: DisplayText::new("এক"),
            depth: 0,
        }],
        pages: vec![entry("/lessons/a/")],
        hints: Hints::default(),
    };
    let pages: BTreeMap<&str, String> = BTreeMap::from([
        (
            "/books/b/",
            "<div class=\"entry-content\"><p>লেখক: রহিম</p></div>".to_owned(),
        ),
        (
            "/lessons/a/",
            format!("<div class=\"entry-content\"><p>{chapter}</p></div>"),
        ),
    ]);
    let mut load = |e: &PageEntry| pages.get(e.url_key.as_str()).cloned();
    Ok(compose(&manifest, &rules, &mut load)?)
}

/// The title and author the source gave in these tests.
fn hints() -> Hints {
    Hints {
        title: Some(DisplayText::new("বইয়ের নাম")),
        author: None,
    }
}

fn document(chapter: &str) -> Result<svc_ingestion::curated::Curated, Failure> {
    let done = composed(chapter)?;
    let facts = BookFacts::default();
    let verdict = validate(&done, &facts, true);
    Ok(write(&done, (&facts, &verdict, &hints()), "rulesethash")?)
}

#[test]
fn the_same_inputs_give_the_same_bytes_and_hash() -> Result<(), Failure> {
    let (a, b) = (document("প্রথম")?, document("প্রথম")?);
    assert_eq!(a, b);
    assert_eq!(a.hash.len(), 64);
    Ok(())
}

#[test]
fn a_changed_text_changes_the_hash() -> Result<(), Failure> {
    assert_ne!(document("প্রথম")?.hash, document("দ্বিতীয়")?.hash);
    Ok(())
}

#[test]
fn the_document_holds_the_tree_blocks_and_validation() -> Result<(), Failure> {
    let doc: Value = serde_json::from_slice(&document("প্রথম")?.bytes)?;
    let at = |p: &str| doc.pointer(p).cloned();
    assert_eq!(at("/version"), Some(Value::from(1)));
    assert_eq!(at("/ruleset_hash"), Some(Value::from("rulesethash")));
    assert_eq!(at("/body/0/source/toc"), Some(Value::from("/lessons/a/")));
    let blocks = doc
        .pointer("/blocks")
        .and_then(Value::as_array)
        .ok_or("blocks")?;
    assert!(
        blocks
            .iter()
            .any(|b| b.get("text") == Some(&Value::from("প্রথম")))
    );
    assert_eq!(at("/completeness/fetched"), Some(Value::from(1)));
    assert_eq!(at("/validation/status"), Some(Value::from("NeedsReview")));
    Ok(())
}

/// The sections of both trees agree in id, title and blocks.
fn assert_same_structure(doc: &svc_ingestion::curated_read::Document, done: &Composed) {
    let ids = |nodes: &[domain_document::Node]| -> Vec<String> {
        nodes
            .iter()
            .map(|n| format!("{} {} {:?}", n.id, n.title.as_str(), n.own_blocks))
            .collect()
    };
    assert_eq!(ids(&doc.tree.body), ids(&done.tree.body));
    assert_eq!(ids(&doc.tree.back), ids(&done.tree.back));
}

/// The blocks come back in reading order with the same content and origin.
fn assert_same_blocks(doc: &svc_ingestion::curated_read::Document, done: &Composed) {
    let order = done.tree.reading_order();
    let wanted: Vec<_> = order.iter().filter_map(|id| done.blocks.get(id)).collect();
    assert_eq!(doc.blocks.len(), wanted.len());
    for (read, original) in doc.blocks.iter().zip(wanted) {
        assert_eq!(
            (read.id, read.kind, &read.text, &read.html, &read.origin),
            (
                original.id,
                original.kind,
                &original.text,
                &original.html,
                &original.origin
            )
        );
    }
}

#[test]
fn a_document_reads_back_to_the_tree_and_blocks_it_was_written_from() -> Result<(), Failure> {
    let done = composed("প্রথম")?;
    let facts = BookFacts::default();
    let verdict = validate(&done, &facts, true);
    let written = write(&done, (&facts, &verdict, &hints()), "rulesethash")?;
    let doc = read(&written.bytes)?;
    assert_eq!(doc.ruleset_hash, "rulesethash");
    assert_eq!(
        doc.title.as_ref().map(DisplayText::as_str),
        Some("বইয়ের নাম")
    );
    assert_eq!(doc.author, None);
    assert_eq!(doc.tree.toc, done.tree.toc);
    assert_eq!(doc.tree.front, done.tree.front);
    assert_same_structure(&doc, &done);
    assert_same_blocks(&doc, &done);
    Ok(())
}

/// The document with one top-level field replaced.
fn tampered(field: &str, value: Value) -> Result<Vec<u8>, Failure> {
    let mut doc: Value = serde_json::from_slice(&document("প্রথম")?.bytes)?;
    doc.as_object_mut()
        .ok_or("object")?
        .insert(field.to_owned(), value);
    Ok(serde_json::to_vec(&doc)?)
}

#[test]
fn a_document_that_is_not_ours_is_refused_and_named() -> Result<(), Failure> {
    assert_eq!(read(b"nope").err(), Some(ReadError::NotJson));
    assert_eq!(
        read(&tampered("version", Value::from(2))?).err(),
        Some(ReadError::Version)
    );
    assert_eq!(
        read(&tampered("toc", Value::from("Never"))?).err(),
        Some(ReadError::Unknown {
            kind: "contents policy",
            value: "Never".to_owned()
        })
    );
    assert_eq!(
        read(&tampered("ruleset_hash", Value::from(7))?).err(),
        Some(ReadError::Field("ruleset_hash"))
    );
    assert!(matches!(
        read(&tampered("blocks", Value::Array(Vec::new()))?).err(),
        Some(ReadError::MissingBlock(_))
    ));
    Ok(())
}

#[test]
fn markup_in_a_stored_block_is_sanitized_again_on_reading() -> Result<(), Failure> {
    let mut doc: Value = serde_json::from_slice(&document("প্রথম")?.bytes)?;
    let first = doc.pointer_mut("/blocks/0/html").ok_or("html")?;
    *first = Value::from("<b>ভালো</b><script>alert(1)</script><img src=x onerror=y>");
    let read = read(&serde_json::to_vec(&doc)?)?;
    let html = read
        .blocks
        .first()
        .map_or_else(String::new, |b| b.html.as_str().to_owned());
    assert!(html.contains("<b>ভালো</b>"), "{html}");
    assert!(
        !html.contains("script") && !html.contains("onerror"),
        "{html}"
    );
    Ok(())
}

fn page_labels() -> svc_ingestion::ruleset_files::PageLabels {
    let text = DisplayText::new;
    svc_ingestion::ruleset_files::PageLabels {
        contents: text("সূচিপত্র"),
        dedication: text("উৎসর্গ"),
        book_info: text("বই বিষয়ক তথ্য"),
        others: text("অন্যান্য"),
    }
}

fn built(
    hints: &Hints,
) -> Result<Result<svc_ingestion::build_package::Built, BuildFailure>, Failure> {
    let done = composed("প্রথম")?;
    let facts = BookFacts::default();
    let verdict = validate(&done, &facts, true);
    let written = write(&done, (&facts, &verdict, hints), "rulesethash")?;
    let doc = read(&written.bytes)?;
    let labels = page_labels();
    let params = BuildParams {
        labels: &labels,
        language: "bn",
        modified: "2026-12-01T00:00:00Z",
        min_chapter_chars: 1,
    };
    let ids = (
        BookId::from_uuid(Uuid::from_u128(1)),
        contracts_ids::VersionId::from_uuid(Uuid::from_u128(2)),
    );
    Ok(build(&doc, ids, &params))
}

#[test]
fn a_curated_document_builds_an_audited_package_and_the_same_bytes_each_time() -> Result<(), Failure>
{
    let first = built(&hints())?.map_err(|e| format!("{e:?}"))?;
    let second = built(&hints())?.map_err(|e| format!("{e:?}"))?;
    assert_eq!(first.epub, second.epub);
    assert!(first.epub.starts_with(b"PK\x03\x04"));
    let opf = first
        .files
        .iter()
        .find(|f| f.path == "OEBPS/content.opf")
        .ok_or("opf")?;
    assert!(String::from_utf8_lossy(&opf.bytes).contains("বইয়ের নাম"));
    Ok(())
}

#[test]
fn a_document_whose_source_gave_no_title_is_not_built() -> Result<(), Failure> {
    let refused = built(&Hints::default())?;
    assert!(matches!(refused, Err(BuildFailure::NoTitle)));
    Ok(())
}

#[test]
#[ignore = "needs Java and tools/epubcheck (run by hand or in the worker image)"]
fn the_package_built_from_a_curated_document_passes_epubcheck() -> Result<(), Failure> {
    let package = built(&hints())?.map_err(|e| format!("{e:?}"))?;
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("curated-epubcheck");
    std::fs::create_dir_all(&dir)?;
    let epub = dir.join("book.epub");
    std::fs::write(&epub, &package.epub)?;
    let jar = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/epubcheck-5.4.0/epubcheck-5.4.0/epubcheck.jar");
    let checker = svc_ingestion::epubcheck::Checker {
        java: "java".into(),
        jar: std::env::var_os("ELIBRARY_EPUBCHECK_JAR").map_or(jar, Into::into),
        heap_mb: 256,
        timeout: std::time::Duration::from_secs(60),
    };
    let verdict = checker.check(&epub, &dir)?;
    assert_eq!(verdict, svc_ingestion::epubcheck::Verdict::Passed);
    Ok(())
}
