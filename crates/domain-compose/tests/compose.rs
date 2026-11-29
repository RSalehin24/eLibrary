//! The composer on synthetic pages (no third-party text): regions of the landing page, Type A
//! body, completeness, and conservation of every block (INV-ING-014, REQ-ING-018).

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_classify::{BackLexicons, Hints, Lexicons, Params};
use domain_compose::{
    ComposeError, Composed, Issue, LeafState, Manifest, PageEntry, ReadFailure, Rules, compose,
};
use domain_document::{Confidence, FrontKind, SourceRef};
use domain_parse::ExtractRules;
use domain_ruleset::Lexicon;
use domain_structure::{TocEntry, TocRules, TypeBRules};
use domain_text::DisplayText;
use proptest::prelude::*;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn lexicon(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

fn others(index: usize, total: usize) -> DisplayText {
    DisplayText::new(&format!("অন্যান্য {}/{}", index + 1, total))
}

fn rules(unnamed: &dyn Fn(usize, usize) -> DisplayText) -> Result<Rules<'_>, Failure> {
    Ok(Rules {
        type_b: TypeBRules::default(),
        toc: TocRules {
            chapter_prefixes: vec!["/lessons/".to_owned()],
            cross_reference_prefixes: vec!["/books/".to_owned()],
        },
        extract: ExtractRules {
            content_class: Some("entry-content".to_owned()),
            chrome_classes: vec![(
                "contents".to_owned(),
                domain_document::ChromeReason::Navigation,
            )],
        },
        front: Lexicons {
            dedication_markers: lexicon("dedication", "উৎসর্গ\n")?,
            info_keys: lexicon("keys", "লেখক\nপ্রকাশক\n")?,
            front_headings: lexicon("fronts", "ভূমিকা\n")?,
            chrome_phrases: lexicon("chrome", "শেয়ার করুন\n")?,
        },
        back: BackLexicons {
            back_headings: lexicon("back", "লেখক পরিচিতি\n")?,
            chrome_phrases: lexicon("chrome", "শেয়ার করুন\n")?,
        },
        params: Params::default(),
        unnamed_back: unnamed,
        back_confidence: Confidence::new(1.0).ok_or("confidence")?,
    })
}

fn entry(path: &str, state: LeafState) -> PageEntry {
    PageEntry {
        url_key: path.to_owned(),
        sha256: format!("hash{}", path.len()),
        state,
    }
}

fn toc(paths: &[&str]) -> Vec<TocEntry> {
    let make = |(i, p): (usize, &&str)| TocEntry {
        path: (*p).to_owned(),
        title: DisplayText::new(&format!("অধ্যায় {i}")),
        depth: 0,
    };
    paths.iter().enumerate().map(make).collect()
}

fn manifest(paths: &[&str], states: &[LeafState]) -> Manifest {
    let pages = paths
        .iter()
        .zip(states)
        .map(|(p, s)| entry(p, *s))
        .collect();
    Manifest {
        book: BookId::from_uuid(Uuid::from_u128(9)),
        landing: entry("/books/b/", LeafState::Text),
        toc: toc(paths),
        pages,
        hints: Hints::default(),
    }
}

const LANDING: &str = r#"<html><body>
<div class="site-nav"><p>মেনু</p></div>
<div class="entry-content">
<p>লেখক: লেখকের নাম</p>
<p><strong>উৎসর্গ</strong></p>
<p>মাকে</p>
<div class="contents"><p>সূচিপত্র</p></div>
<p><strong>লেখক পরিচিতি</strong></p>
<p>তিনি একজন লেখক ছিলেন এবং অনেক বই লিখেছেন।</p>
</div>
<div class="footer-nav"><p>পাদটীকা</p></div>
</body></html>"#;

fn chapter(n: usize) -> String {
    format!(
        "<html><body><div class=\"entry-content\"><p>প্রথম অনুচ্ছেদ {n}</p><p>দ্বিতীয় অনুচ্ছেদ {n}</p></div><div class=\"footer-nav\"><p>নিচের মেনু</p></div></body></html>"
    )
}

fn run(m: &Manifest, texts: &BTreeMap<String, String>) -> Result<Composed, Failure> {
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let mut load = |e: &PageEntry| texts.get(&e.url_key).cloned();
    Ok(compose(m, &rules, &mut load)?)
}

fn texts(paths: &[&str]) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, String> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| ((*p).to_owned(), chapter(i)))
        .collect();
    all.insert("/books/b/".to_owned(), LANDING.to_owned());
    all
}

const PATHS: [&str; 3] = ["/lessons/a/", "/lessons/b/", "/lessons/c/"];

#[test]
fn a_complete_book_composes_with_every_block_accounted_for() -> Result<(), Failure> {
    let m = manifest(&PATHS, &[LeafState::Text; 3]);
    let done = run(&m, &texts(&PATHS))?;
    assert!(done.completeness.is_complete());
    assert_eq!(done.completeness.expected, 3);
    assert_eq!(done.completeness.fetched, 3);
    assert!(done.issues.is_empty(), "{:?}", done.issues);
    assert_eq!(done.tree.body.len(), 3);
    assert!(done.tree.body.iter().all(|n| n.own_blocks.len() == 2));
    let kinds: Vec<FrontKind> = done.tree.front.iter().map(|s| s.kind).collect();
    assert!(kinds.contains(&FrontKind::BookInfo), "{kinds:?}");
    assert!(kinds.contains(&FrontKind::Dedication), "{kinds:?}");
    assert_eq!(done.tree.back.len(), 1);
    let total = done.ledger.placed_count() + done.ledger.dropped_count();
    assert!(total > done.blocks.len(), "chrome is counted too");
    Ok(())
}

#[test]
fn furniture_before_and_after_the_content_moves_nothing() -> Result<(), Failure> {
    let done = run(&manifest(&PATHS, &[LeafState::Text; 3]), &texts(&PATHS))?;
    assert!(
        !done.tree.front.is_empty(),
        "a site header does not empty the front"
    );
    assert!(
        !done.tree.back.is_empty(),
        "the content after the contents is the back matter"
    );
    let placed: Vec<&str> = done
        .tree
        .reading_order()
        .iter()
        .filter_map(|id| done.blocks.get(id))
        .map(|b| b.text.as_str())
        .collect();
    for furniture in ["মেনু", "পাদটীকা", "নিচের মেনু", "সূচিপত্র"]
    {
        assert!(!placed.contains(&furniture), "{furniture} was placed");
    }
    Ok(())
}

#[test]
fn a_locked_chapter_is_reported_and_missing() -> Result<(), Failure> {
    let states = [LeafState::Text, LeafState::Locked, LeafState::Text];
    let done = run(&manifest(&PATHS, &states), &texts(&PATHS))?;
    assert_eq!(done.completeness.missing, vec!["/lessons/b/".to_owned()]);
    assert!(!done.completeness.is_complete());
    assert!(done.issues.contains(&Issue::Locked {
        path: "/lessons/b/".to_owned()
    }));
    Ok(())
}

#[test]
fn an_empty_at_source_chapter_is_recorded_not_missing() -> Result<(), Failure> {
    let states = [LeafState::Text, LeafState::EmptyAtSource, LeafState::Text];
    let done = run(&manifest(&PATHS, &states), &texts(&PATHS))?;
    assert!(done.completeness.is_complete());
    assert_eq!(done.completeness.empty_at_source, 1);
    assert!(done.issues.is_empty(), "{:?}", done.issues);
    Ok(())
}

#[test]
fn a_chapter_page_with_only_furniture_counts_as_empty() -> Result<(), Failure> {
    let mut all = texts(&PATHS);
    all.insert(
        "/lessons/a/".to_owned(),
        "<html><body><div class=\"entry-content\"></div><div class=\"footer-nav\"><p>মেনু</p></div></body></html>".to_owned(),
    );
    let done = run(&manifest(&PATHS, &[LeafState::Text; 3]), &all)?;
    assert_eq!(done.completeness.empty_at_source, 1);
    assert!(done.completeness.is_complete());
    Ok(())
}

#[test]
fn a_missing_cache_file_is_unreadable_not_silent() -> Result<(), Failure> {
    let mut all = texts(&PATHS);
    all.remove("/lessons/c/");
    let done = run(&manifest(&PATHS, &[LeafState::Text; 3]), &all)?;
    assert_eq!(done.completeness.missing, vec!["/lessons/c/".to_owned()]);
    let missing = Issue::Unreadable {
        path: "/lessons/c/".to_owned(),
        failure: ReadFailure::Missing,
    };
    assert!(done.issues.contains(&missing));
    Ok(())
}

#[test]
fn a_leaf_without_a_manifest_entry_is_not_fetched() -> Result<(), Failure> {
    let mut m = manifest(&PATHS, &[LeafState::Text; 3]);
    m.pages.pop();
    let done = run(&m, &texts(&PATHS))?;
    let issue = Issue::NotFetched {
        path: "/lessons/c/".to_owned(),
    };
    assert!(done.issues.contains(&issue));
    assert_eq!(done.completeness.missing, vec!["/lessons/c/".to_owned()]);
    Ok(())
}

#[test]
fn pages_no_node_asked_for_are_listed_and_never_read() -> Result<(), Failure> {
    let mut m = manifest(&PATHS, &[LeafState::Text; 3]);
    m.toc.push(TocEntry {
        path: "/books/other/".to_owned(),
        title: DisplayText::new("অন্য বই"),
        depth: 0,
    });
    m.pages.push(entry("/books/other/", LeafState::Text));
    let done = run(&m, &texts(&PATHS))?;
    assert_eq!(done.unused_pages, vec!["/books/other/".to_owned()]);
    assert_eq!(done.excluded.len(), 1);
    Ok(())
}

#[test]
fn a_contents_without_chapters_is_refused() -> Result<(), Failure> {
    let mut m = manifest(&PATHS, &[LeafState::Text; 3]);
    m.toc = toc(&["/books/other/"]);
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let mut load = |_: &PageEntry| None;
    let err = compose(&m, &rules, &mut load).err();
    assert_eq!(err, Some(ComposeError::NoContents));
    Ok(())
}

#[test]
fn an_unreachable_landing_page_stops_the_composition() -> Result<(), Failure> {
    let mut m = manifest(&PATHS, &[LeafState::Text; 3]);
    m.landing.state = LeafState::Unreachable;
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let mut load = |_: &PageEntry| None;
    let err = compose(&m, &rules, &mut load).err();
    assert!(matches!(err, Some(ComposeError::LandingUnavailable(_))));
    Ok(())
}

#[test]
fn composing_twice_gives_the_same_tree() -> Result<(), Failure> {
    let m = manifest(&PATHS, &[LeafState::Text; 3]);
    let first = run(&m, &texts(&PATHS))?;
    let second = run(&m, &texts(&PATHS))?;
    assert_eq!(first.tree, second.tree);
    assert_eq!(first.completeness, second.completeness);
    Ok(())
}

#[test]
fn body_nodes_keep_their_source_paths() -> Result<(), Failure> {
    let done = run(&manifest(&PATHS, &[LeafState::Text; 3]), &texts(&PATHS))?;
    let paths: Vec<String> = done
        .tree
        .body
        .iter()
        .filter_map(|n| match &n.source {
            SourceRef::Toc { path } => Some(path.clone()),
            SourceRef::Inferred { .. } => None,
        })
        .collect();
    assert_eq!(paths, PATHS.map(str::to_owned).to_vec());
    Ok(())
}

fn state_of(code: u8) -> LeafState {
    match code % 4 {
        0 => LeafState::Text,
        1 => LeafState::EmptyAtSource,
        2 => LeafState::Locked,
        _ => LeafState::Unreachable,
    }
}

proptest! {
    /// Whatever the states of the chapters, the composition either fails loudly or accounts
    /// for every block, and the counts add up to the leaves of the contents.
    #[test]
    fn counts_add_up_and_conservation_holds(codes in proptest::collection::vec(0u8..8, 1..6)) {
        let owned: Vec<String> = (0..codes.len()).map(|i| format!("/lessons/{i}/")).collect();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        let states: Vec<LeafState> = codes.iter().map(|c| state_of(*c)).collect();
        let m = manifest(&paths, &states);
        let all = texts(&paths);
        let done = run(&m, &all).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let c = &done.completeness;
        prop_assert_eq!(c.expected, paths.len());
        prop_assert_eq!(c.fetched + c.empty_at_source + c.missing.len(), c.expected);
        prop_assert!(done.ledger.verify().is_ok());
    }
}

#[test]
fn a_locked_chapter_asks_for_a_locked_source_review() -> Result<(), Failure> {
    use domain_compose::{BookFacts, ReviewKind, Status, validate};
    let states = [LeafState::Text, LeafState::Locked, LeafState::Text];
    let done = run(&manifest(&PATHS, &states), &texts(&PATHS))?;
    let verdict = validate(&done, &BookFacts::default(), true);
    assert_eq!(verdict.status, Status::NeedsReview);
    let locked = verdict.findings.iter().find(|f| f.code == "source.locked");
    assert_eq!(locked.map(|f| f.review), Some(ReviewKind::LockedSource));
    assert_eq!(locked.map(|f| f.subject.as_str()), Some("/lessons/b/"));
    Ok(())
}

// Type B: no contents list, the landing page is the whole book.

fn chapter_html(h: &str) -> String {
    [
        "<h2>",
        h,
        "</h2><p>প্রথম অনুচ্ছেদ ",
        h,
        "</p><p>দ্বিতীয় অনুচ্ছেদ ",
        h,
        "</p>",
    ]
    .concat()
}

fn single_page(chapters: &[&str]) -> String {
    let body: String = chapters.iter().map(|h| chapter_html(h)).collect();
    format!(
        "<html><body><div class=\"entry-content\"><h1>বইয়ের নাম</h1><p>লেখক: লেখকের নাম</p>{body}<h2>লেখক পরিচিতি</h2><p>তিনি একজন লেখক ছিলেন।</p></div></body></html>"
    )
}

fn single_manifest() -> Manifest {
    let mut m = manifest(&[], &[]);
    m.hints = Hints {
        title: Some(DisplayText::new("বইয়ের নাম")),
        author: Some(DisplayText::new("লেখকের নাম")),
    };
    m
}

fn run_single(m: &Manifest, page: &str) -> Result<Composed, Failure> {
    let texts = BTreeMap::from([("/books/b/".to_owned(), page.to_owned())]);
    run(m, &texts)
}

#[test]
fn a_page_without_contents_is_cut_into_front_body_and_back() -> Result<(), Failure> {
    let done = run_single(&single_manifest(), &single_page(&["১। শুরু", "২। শেষ"]))?;
    assert_eq!(done.tree.body.len(), 2);
    assert!(done.tree.body.iter().all(|n| n.own_blocks.len() == 3));
    assert!(done.tree.body.iter().all(|n| !n.evidence.is_empty()));
    assert!(
        done.tree
            .body
            .iter()
            .all(|n| matches!(n.source, SourceRef::Inferred { .. }))
    );
    let kinds: Vec<FrontKind> = done.tree.front.iter().map(|s| s.kind).collect();
    assert!(kinds.contains(&FrontKind::BookInfo), "{kinds:?}");
    assert_eq!(done.tree.back.len(), 1);
    assert_eq!(done.completeness.expected, 1);
    assert!(done.completeness.is_complete());
    assert!(done.issues.is_empty(), "{:?}", done.issues);
    Ok(())
}

#[test]
fn a_single_page_composes_the_same_twice() -> Result<(), Failure> {
    let page = single_page(&["১। শুরু", "২। শেষ"]);
    let a = run_single(&single_manifest(), &page)?;
    let b = run_single(&single_manifest(), &page)?;
    assert_eq!(a.tree, b.tree);
    Ok(())
}

#[test]
fn chapters_out_of_order_are_ambiguous_not_corrected() -> Result<(), Failure> {
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let texts = BTreeMap::from([("/books/b/".to_owned(), single_page(&["২। শেষ", "১। শুরু"]))]);
    let mut load = |e: &PageEntry| texts.get(&e.url_key).cloned();
    let err = compose(&single_manifest(), &rules, &mut load).err();
    assert!(matches!(err, Some(ComposeError::Ambiguous(_))), "{err:?}");
    Ok(())
}

#[test]
fn a_page_without_boundaries_is_one_flow_chapter() -> Result<(), Failure> {
    let page = "<html><body><div class=\"entry-content\"><p>একটি লম্বা অনুচ্ছেদ যেখানে কোনো শিরোনাম নেই।</p><p>আরেকটি অনুচ্ছেদ।</p></div></body></html>";
    let done = run_single(&single_manifest(), page)?;
    assert_eq!(done.tree.body.len(), 1);
    assert_eq!(
        done.tree
            .body
            .iter()
            .map(|n| n.own_blocks.len())
            .sum::<usize>(),
        2
    );
    Ok(())
}

#[test]
fn a_page_without_contents_needs_a_title() -> Result<(), Failure> {
    let mut m = single_manifest();
    m.hints.title = None;
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let mut load = |_: &PageEntry| None;
    assert_eq!(
        compose(&m, &rules, &mut load).err(),
        Some(ComposeError::NoTitle)
    );
    Ok(())
}

#[test]
fn an_empty_page_has_no_body() -> Result<(), Failure> {
    let page = "<html><body><div class=\"entry-content\"></div></body></html>";
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let texts = BTreeMap::from([("/books/b/".to_owned(), page.to_owned())]);
    let mut load = |e: &PageEntry| texts.get(&e.url_key).cloned();
    let err = compose(&single_manifest(), &rules, &mut load).err();
    assert_eq!(err, Some(ComposeError::NoBody));
    Ok(())
}
