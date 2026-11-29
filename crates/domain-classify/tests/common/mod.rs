//! Shared builders for the classification tests.

use domain_classify::{Hints, Lexicons};
use domain_document::{Block, BlockKind, Mark, Origin, PageRef};
use domain_html::{Profile, sanitize};
use domain_ruleset::Lexicon;
use domain_text::DisplayText;

pub type Failure = Box<dyn std::error::Error>;

pub fn lexicon(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

pub fn lexicons() -> Result<Lexicons, Failure> {
    Ok(Lexicons {
        dedication_markers: lexicon("dedication", "উৎসর্গ\n")?,
        info_keys: lexicon("keys", "লেখক\nঅনুবাদক\nপ্রকাশক\nপ্রথম প্রকাশ\n")?,
        front_headings: lexicon("fronts", "ভূমিকা\nমুখবন্ধ\n")?,
        chrome_phrases: lexicon("chrome", "বুকমার্ক করুন\nশেয়ার করুন\n")?,
    })
}

pub fn block(n: u32, kind: BlockKind, (text, marks): (&str, &[Mark])) -> Block {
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

pub fn prose(n: u32, text: &str) -> Block {
    block(n, BlockKind::Paragraph, (text, &[]))
}

pub fn strong(n: u32, text: &str) -> Block {
    block(n, BlockKind::Paragraph, (text, &[Mark::StrongOnly]))
}

pub fn hints() -> Hints {
    Hints {
        title: Some(DisplayText::new("বইয়ের নাম")),
        author: Some(DisplayText::new("লেখকের নাম")),
    }
}
