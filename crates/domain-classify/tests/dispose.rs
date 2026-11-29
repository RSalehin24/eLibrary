//! Back-region labeling and the post-decode rules R1 to R8: every block gets exactly one fate,
//! a fact appears once, and every drop has a reason (classification README, TST-ING-021).

mod common;

use common::{Failure, block, hints, lexicon, lexicons, prose, strong};
use domain_classify::{
    BackLexicons, Classified, Context, Decision, Fate, Label, Params, classify_back,
    classify_front, dispose,
};
use domain_document::{Block, BlockId, BlockKind, Mark, ReasonCode};
use proptest::prelude::*;

const LONG: &str = "এই লাইনটি যথেষ্ট দীর্ঘ যাতে নকল ধরা পড়ে";

fn back_lexicons() -> Result<BackLexicons, Failure> {
    Ok(BackLexicons {
        back_headings: lexicon("back", "লেখক পরিচিতি\nগ্রন্থপঞ্জি\n")?,
        chrome_phrases: lexicon("chrome", "শেয়ার করুন\n")?,
    })
}

fn front(blocks: &[Block]) -> Result<Classified, Failure> {
    classify_front(blocks, &lexicons()?, &hints()).ok_or_else(|| "no decoding".into())
}

fn ctx<'a>(linked_toc: bool, elsewhere: &'a [(BlockId, &'a str)]) -> Context<'a> {
    Context {
        params: Params::default(),
        linked_toc,
        elsewhere,
    }
}

fn fates(blocks: &[Block], context: &Context<'_>) -> Result<Vec<Fate>, Failure> {
    let decisions = front(blocks)?.decisions;
    let disposed = dispose(blocks, &decisions, context).ok_or("mismatch")?;
    Ok(disposed.fates.into_iter().map(|(_, f)| f).collect())
}

// ---- the back region ----

fn back_labels(back: &[Block]) -> Result<Vec<Label>, Failure> {
    let result = classify_back(back, &back_lexicons()?).ok_or("no decoding")?;
    Ok(result.decisions.iter().map(|d| d.label).collect())
}

#[test]
fn a_back_region_gets_headings_prose_furniture_and_separators() -> Result<(), Failure> {
    let back = [
        strong(0, "লেখক পরিচিতি"),
        prose(1, "তিনি ঢাকায় জন্মেছেন"),
        block(2, BlockKind::Separator, ("", &[])),
        prose(3, "শেয়ার করুন"),
        prose(4, "গ্রন্থপঞ্জি"),
    ];
    assert_eq!(
        back_labels(&back)?,
        [
            Label::BackHeading,
            Label::BackProse,
            Label::Separator,
            Label::Chrome,
            // Not strong, so not a heading: a whole-text hit needs heading shape.
            Label::BackProse
        ]
    );
    Ok(())
}

#[test]
fn no_front_label_can_appear_in_a_back_region() -> Result<(), Failure> {
    // These texts would be a title, a dedication marker and a key line in a front region.
    let back = [
        prose(0, "বইয়ের নাম"),
        strong(1, "উৎসর্গ"),
        prose(2, "লেখক: কেউ"),
    ];
    assert!(back_labels(&back)?.iter().all(|l| matches!(
        l,
        Label::BackHeading | Label::BackProse | Label::Separator | Label::Chrome
    )));
    Ok(())
}

#[test]
fn back_rules_are_named_and_an_empty_region_is_empty() -> Result<(), Failure> {
    let result = classify_back(&[strong(0, "গ্রন্থপঞ্জি")], &back_lexicons()?).ok_or("none")?;
    assert_eq!(
        result.decisions.first().map(|d| d.rules.clone()),
        Some(vec!["back.heading_name"])
    );
    let empty = classify_back(&[], &back_lexicons()?).ok_or("none")?;
    assert_eq!(empty.decisions, []);
    Ok(())
}

#[test]
fn a_back_region_disposes_into_sections_and_drops_furniture() -> Result<(), Failure> {
    let back = [
        strong(0, "লেখক পরিচিতি"),
        prose(1, "তিনি ঢাকায় জন্মেছেন"),
        prose(2, "শেয়ার করুন"),
    ];
    let decisions = classify_back(&back, &back_lexicons()?)
        .ok_or("none")?
        .decisions;
    let disposed = dispose(&back, &decisions, &ctx(false, &[])).ok_or("mismatch")?;
    let fates: Vec<Fate> = disposed.fates.iter().map(|(_, f)| *f).collect();
    assert_eq!(
        fates,
        [
            Fate::Section(0),
            Fate::Section(0),
            Fate::Dropped(ReasonCode::SourceChrome)
        ]
    );
    assert_eq!(disposed.sections.len(), 1);
    assert_eq!(
        disposed.sections.first().and_then(|s| s.heading),
        Some(back[0].id)
    );
    Ok(())
}

// ---- the post-decode rules ----

#[test]
fn a_typical_front_is_sorted_into_its_places() -> Result<(), Failure> {
    let blocks = [
        prose(0, "বইয়ের নাম"),
        prose(1, "লেখকের নাম"),
        prose(2, "লেখক: কেউ একজন"),
        strong(3, "উৎসর্গ"),
        prose(4, "মাকে"),
        strong(5, "ভূমিকা"),
        prose(6, "এই বইটি লেখার কারণ অনেক"),
    ];
    assert_eq!(
        fates(&blocks, &ctx(false, &[]))?,
        [
            Fate::Dropped(ReasonCode::TitleAuthorEcho),
            Fate::Dropped(ReasonCode::TitleAuthorEcho),
            Fate::BookInfo,
            Fate::Dropped(ReasonCode::PromotedCopy),
            Fate::Dedication,
            Fate::Section(0),
            Fate::Section(0),
        ]
    );
    Ok(())
}

#[test]
fn a_title_only_front_creates_no_preamble() -> Result<(), Failure> {
    let blocks = [prose(0, "বইয়ের নাম"), prose(1, "লেখকের নাম")];
    let decisions = front(&blocks)?.decisions;
    let disposed = dispose(&blocks, &decisions, &ctx(false, &[])).ok_or("mismatch")?;
    assert_eq!(disposed.sections, []);
    assert!(
        disposed
            .fates
            .iter()
            .all(|(_, f)| *f == Fate::Dropped(ReasonCode::TitleAuthorEcho))
    );
    Ok(())
}

#[test]
fn a_dedication_ends_at_a_separator_and_at_the_length_cap() -> Result<(), Failure> {
    let long = "ক".repeat(Params::default().dedication_cap_chars + 1);
    let blocks = [
        strong(0, "উৎসর্গ"),
        prose(1, "মাকে"),
        block(2, BlockKind::Separator, ("", &[])),
        prose(3, "এটি ভূমিকা নয় তবু গদ্য"),
        strong(4, "উৎসর্গ"),
        prose(5, &long),
    ];
    assert_eq!(
        fates(&blocks, &ctx(false, &[]))?,
        [
            Fate::Dropped(ReasonCode::PromotedCopy),
            Fate::Dedication,
            Fate::Dropped(ReasonCode::SeparatorOnly),
            Fate::Section(0),
            Fate::Dropped(ReasonCode::PromotedCopy),
            Fate::Section(1),
        ]
    );
    Ok(())
}

#[test]
fn a_repeated_text_stays_where_it_is_most_specific() -> Result<(), Failure> {
    // The prose line repeats the book-information line's text: the more specific place keeps it.
    let key_line = format!("লেখক: {LONG}");
    let blocks = [prose(0, &key_line), prose(1, &key_line)];
    let seen = fates(&blocks, &ctx(false, &[]))?;
    assert_eq!(seen.first(), Some(&Fate::BookInfo));
    assert_eq!(
        seen.get(1),
        Some(&Fate::Dropped(ReasonCode::DuplicateOf(blocks[0].id)))
    );
    // A text placed elsewhere wins over everything here; short texts are never compared.
    let other = BlockId::derive("x", "y", 9);
    let elsewhere = [(other, LONG)];
    let later = [prose(0, LONG), prose(1, "মাকে"), prose(2, "মাকে")];
    assert_eq!(
        fates(&later, &ctx(false, &elsewhere))?,
        [
            Fate::Dropped(ReasonCode::DuplicateOf(other)),
            Fate::Section(0),
            Fate::Section(0)
        ]
    );
    Ok(())
}

#[test]
fn an_unnamed_section_that_loses_every_block_disappears() -> Result<(), Failure> {
    let blocks = [
        strong(0, "ভূমিকা"),
        prose(1, LONG),
        block(2, BlockKind::Separator, ("", &[])),
        prose(3, LONG),
    ];
    let decisions = front(&blocks)?.decisions;
    let disposed = dispose(&blocks, &decisions, &ctx(false, &[])).ok_or("mismatch")?;
    assert_eq!(disposed.sections.len(), 1);
    assert_eq!(
        disposed.fates.get(3).map(|(_, f)| *f),
        Some(Fate::Dropped(ReasonCode::DuplicateOf(blocks[1].id)))
    );
    Ok(())
}

#[test]
fn an_inline_contents_list_is_dropped_only_when_a_linked_one_exists() -> Result<(), Failure> {
    let blocks = [block(
        0,
        BlockKind::Paragraph,
        ("অধ্যায় এক", &[Mark::HasLink]),
    )];
    assert_eq!(
        fates(&blocks, &ctx(true, &[]))?,
        [Fate::Dropped(ReasonCode::InlineTocSuperseded)]
    );
    assert_eq!(fates(&blocks, &ctx(false, &[]))?, [Fate::Section(0)]);
    Ok(())
}

#[test]
fn text_with_nothing_left_after_normalization_is_dropped_with_its_reason() -> Result<(), Failure> {
    let blocks = [prose(0, "\u{200c}"), prose(1, "লেখা")];
    assert_eq!(
        fates(&blocks, &ctx(false, &[]))?,
        [
            Fate::Dropped(ReasonCode::EmptyAfterNormalization),
            Fate::Section(0)
        ]
    );
    Ok(())
}

#[test]
fn decisions_that_do_not_match_the_blocks_are_refused() {
    let blocks = [prose(0, "লেখা")];
    let none: [Decision; 0] = [];
    assert!(dispose(&blocks, &none, &ctx(false, &[])).is_none());
}

// ---- properties ----

const POOL: [&str; 8] = [
    "বইয়ের নাম",
    "লেখক: কেউ একজন",
    "উৎসর্গ",
    "ভূমিকা",
    "মাকে",
    "এই লাইনটি যথেষ্ট দীর্ঘ যাতে নকল ধরা পড়ে",
    "বুকমার্ক করুন",
    "অন্য একটি যথেষ্ট দীর্ঘ লাইন যা একবারই আছে",
];

fn region_block((n, (pick, strong_only, sep)): (usize, (usize, bool, bool))) -> Block {
    let text = POOL.get(pick).copied().unwrap_or("");
    let n = u32::try_from(n).unwrap_or(0);
    match (sep, strong_only) {
        (true, _) => block(n, BlockKind::Separator, ("", &[])),
        (false, true) => strong(n, text),
        (false, false) => prose(n, text),
    }
}

fn region() -> impl Strategy<Value = Vec<Block>> {
    let items = proptest::collection::vec((0..POOL.len(), any::<bool>(), any::<bool>()), 0..12);
    items.prop_map(|items| items.into_iter().enumerate().map(region_block).collect())
}

proptest! {
    /// One fate per block; a duplicate points at a block that is itself placed; every section
    /// index exists and no unnamed section is empty.
    #[test]
    fn every_block_has_one_sound_fate(blocks in region()) {
        let lexicons = lexicons().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let decisions = classify_front(&blocks, &lexicons, &hints())
            .map_or_else(Vec::new, |c| c.decisions);
        let disposed = dispose(&blocks, &decisions, &ctx(false, &[])).ok_or_else(|| TestCaseError::fail("mismatch"))?;
        prop_assert_eq!(disposed.fates.len(), blocks.len());
        let placed = |id: &BlockId| disposed.fates.iter().any(|(b, f)| b == id && !matches!(f, Fate::Dropped(_)));
        for (_, fate) in &disposed.fates {
            match fate {
                Fate::Section(i) => prop_assert!(*i < disposed.sections.len()),
                Fate::Dropped(ReasonCode::DuplicateOf(kept)) => prop_assert!(placed(kept)),
                Fate::BookInfo | Fate::Dedication | Fate::Dropped(_) => {}
            }
        }
        for (i, section) in disposed.sections.iter().enumerate() {
            let used = disposed.fates.iter().any(|(_, f)| *f == Fate::Section(i));
            prop_assert!(section.heading.is_some() || used);
        }
    }
}
