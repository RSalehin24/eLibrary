//! The book the package tests build: a three-chapter tree with a dedication.

use std::collections::BTreeMap;

use contracts_ids::{BookId, SectionId, VersionId};
use domain_builders::{BookMeta, BuildInput, Contributor, Cover, Font, Labels, Role};
use domain_document::{Block, BlockKind, FrontKind, FrontSlot, Origin, PageRef, SectionTree};
use domain_html::{Profile, sanitize};
use domain_structure::{PageBody, TocEntry, TocRules, attach, build_type_a};
use domain_text::DisplayText;
use uuid::Uuid;

pub type Failure = Box<dyn std::error::Error>;

fn block(path: &str, text: &str) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: path.to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("p[{path}]"),
        ordinal: 0,
    };
    let html = sanitize(Profile::Inline, text).unwrap_or_else(|_| unreachable!());
    Block::new(origin, BlockKind::Paragraph, (DisplayText::new(text), html))
}

pub struct Fixture {
    pub tree: SectionTree,
    pub blocks: Vec<Block>,
    pub meta: BookMeta,
    pub labels: Labels,
}

fn toc_tree() -> (SectionTree, Vec<Block>) {
    let book = BookId::from_uuid(Uuid::from_u128(1));
    let entries: Vec<TocEntry> = [("/p/0", "এক", 0), ("/p/1", "এক-ক", 1), ("/p/2", "দুই", 0)]
        .iter()
        .map(|(path, title, depth)| TocEntry {
            path: (*path).to_owned(),
            title: DisplayText::new(title),
            depth: *depth,
        })
        .collect();
    let rules = TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: vec![],
    };
    let mut tree = build_type_a(book, &entries, &rules).tree;
    let blocks: Vec<Block> = ["/p/0", "/p/1", "/p/2"]
        .iter()
        .map(|path| block(path, &format!("লেখা {path}<br>লাইন")))
        .collect();
    let pages: BTreeMap<String, PageBody> = ["/p/0", "/p/1", "/p/2"]
        .iter()
        .zip(&blocks)
        .map(|(path, b)| ((*path).to_owned(), PageBody::Blocks(vec![b.id])))
        .collect();
    attach(&mut tree, pages);
    (tree, blocks)
}

fn book_meta() -> BookMeta {
    BookMeta {
        title: DisplayText::new("বইয়ের নাম"),
        language: "bn".to_owned(),
        contributors: vec![Contributor {
            name: DisplayText::new("লেখক"),
            role: Role::Author,
        }],
        publisher: None,
        date: None,
        series: None,
        modified: "2026-11-29T00:00:00Z".to_owned(),
    }
}

fn labels() -> Labels {
    Labels {
        contents: DisplayText::new("সূচিপত্র"),
        dedication: DisplayText::new("উৎসর্গ"),
        book_info: DisplayText::new("বই বিষয়ক তথ্য"),
        others: DisplayText::new("অন্যান্য"),
    }
}

pub fn fixture() -> Fixture {
    let (mut tree, mut blocks) = toc_tree();
    let dedication = block("front", "প্রিয়জনকে");
    tree.front = vec![FrontSlot {
        id: SectionId::from_uuid(Uuid::from_u128(77)),
        kind: FrontKind::Dedication,
        title: None,
        blocks: vec![dedication.id],
    }];
    blocks.push(dedication);
    Fixture {
        tree,
        blocks,
        meta: book_meta(),
        labels: labels(),
    }
}

pub fn input<'a>(f: &'a Fixture, cover: Option<&'a Cover>, fonts: &'a [Font]) -> BuildInput<'a> {
    BuildInput {
        book: BookId::from_uuid(Uuid::from_u128(1)),
        version: VersionId::from_uuid(Uuid::from_u128(2)),
        meta: &f.meta,
        labels: &f.labels,
        tree: &f.tree,
        blocks: &f.blocks,
        book_info: &[],
        cover,
        fonts,
    }
}
