//! Front-region labeling: rules fire with evidence, the grammar keeps the sequence legal, ties
//! and low margins are visible (classification README).

use domain_classify::{Hints, Label, Lexicons, classify_front};
use domain_document::{Block, BlockKind, Mark, Origin, PageRef};
use domain_html::{Profile, sanitize};
use domain_ruleset::Lexicon;
use domain_text::DisplayText;

type Failure = Box<dyn std::error::Error>;

fn lexicon(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

fn lexicons() -> Result<Lexicons, Failure> {
    Ok(Lexicons {
        dedication_markers: lexicon("dedication", "উৎসর্গ\n")?,
        info_keys: lexicon("keys", "লেখক\nঅনুবাদক\nপ্রকাশক\nপ্রথম প্রকাশ\n")?,
        front_headings: lexicon("fronts", "ভূমিকা\nমুখবন্ধ\n")?,
        chrome_phrases: lexicon("chrome", "বুকমার্ক করুন\nশেয়ার করুন\n")?,
    })
}

fn block(n: u32, kind: BlockKind, (text, marks): (&str, &[Mark])) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: "/b".to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("p[{n}]"),
        ordinal: n,
    };
    let html = sanitize(Profile::Inline, text).unwrap_or_else(|_| unreachable!());
    let mut block = Block::new(origin, kind, (DisplayText::new(text), html));
    block.marks = marks.iter().fold(block.marks, |m, mark| m.with(*mark));
    block
}

fn prose(n: u32, text: &str) -> Block {
    block(n, BlockKind::Paragraph, (text, &[]))
}

fn hints() -> Hints {
    Hints {
        title: Some(DisplayText::new("বইয়ের নাম")),
        author: Some(DisplayText::new("লেখকের নাম")),
    }
}

fn labels(front: &[Block]) -> Result<Vec<Label>, Failure> {
    let result = classify_front(front, &lexicons()?, &hints()).ok_or("no decoding")?;
    Ok(result.decisions.iter().map(|d| d.label).collect())
}

fn typical_front() -> Vec<Block> {
    vec![
        prose(0, "বইয়ের নাম"),
        prose(1, "লেখকের নাম"),
        prose(2, "লেখক: কেউ একজন"),
        block(3, BlockKind::Paragraph, ("উৎসর্গ", &[Mark::StrongOnly])),
        prose(4, "মাকে"),
        block(5, BlockKind::Paragraph, ("ভূমিকা", &[Mark::StrongOnly])),
        prose(6, "এই বইটি লেখার কারণ অনেক"),
    ]
}

#[test]
fn a_typical_front_gets_its_parts() -> Result<(), Failure> {
    assert_eq!(
        labels(&typical_front())?,
        [
            Label::Title,
            Label::AuthorLine,
            Label::BookInfoKV,
            Label::Dedication,
            Label::FrontProse,
            Label::FrontHeading,
            Label::FrontProse
        ]
    );
    Ok(())
}

#[test]
fn each_decision_names_the_rule_that_decided() -> Result<(), Failure> {
    let result = classify_front(&typical_front(), &lexicons()?, &hints()).ok_or("no decoding")?;
    let rules = |at: usize| result.decisions.get(at).map(|d| d.rules.clone());
    assert_eq!(rules(0), Some(vec!["title.echo"]));
    assert_eq!(rules(2), Some(vec!["kv.role_label"]));
    assert_eq!(rules(3), Some(vec!["dedication.marker_heading"]));
    assert_eq!(rules(4), Some(vec![]));
    Ok(())
}

#[test]
fn the_grammar_blocks_a_second_title_and_a_stray_author_line() -> Result<(), Failure> {
    // The title text appears twice; only the first may be a Title. The author line must follow
    // the title group, so after a dedication it falls back to prose.
    let front = [
        prose(0, "বইয়ের নাম"),
        prose(1, "বইয়ের নাম"),
        block(2, BlockKind::Paragraph, ("উৎসর্গ", &[Mark::StrongOnly])),
        prose(3, "লেখকের নাম"),
    ];
    let seen = labels(&front)?;
    assert_eq!(seen.first(), Some(&Label::Title));
    assert_eq!(seen.iter().filter(|l| **l == Label::Title).count(), 1);
    assert_eq!(seen.get(3), Some(&Label::FrontProse));
    Ok(())
}

#[test]
fn chrome_links_and_separators_are_labeled_by_shape() -> Result<(), Failure> {
    let front = [
        prose(0, "বুকমার্ক করুন"),
        block(1, BlockKind::Paragraph, ("অধ্যায় এক", &[Mark::HasLink])),
        block(2, BlockKind::Separator, ("", &[])),
        prose(3, "লেখা"),
    ];
    assert_eq!(
        labels(&front)?,
        [
            Label::Chrome,
            Label::InlineToc,
            Label::Separator,
            Label::FrontProse
        ]
    );
    Ok(())
}

#[test]
fn whole_tokens_only_and_an_empty_front_is_just_the_body() -> Result<(), Failure> {
    // "লেখকগণ: ..." must not match the role label লেখক.
    let seen = labels(&[prose(0, "লেখকগণ: অনেকে")])?;
    assert_eq!(seen, [Label::FrontProse]);
    assert_eq!(labels(&[])?, Vec::<Label>::new());
    Ok(())
}

#[test]
fn the_result_is_deterministic_and_reports_the_margin() -> Result<(), Failure> {
    let front = [prose(0, "বইয়ের নাম"), prose(1, "মাকে")];
    let first = classify_front(&front, &lexicons()?, &hints());
    assert_eq!(first, classify_front(&front, &lexicons()?, &hints()));
    assert!(first.and_then(|c| c.margin).is_some_and(|m| m > 0));
    Ok(())
}
