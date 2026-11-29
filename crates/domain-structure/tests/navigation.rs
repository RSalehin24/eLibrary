//! Navigation: the contents page, nav document and NCX come from one value (REQ-ING-015,
//! INV-ING-015): reading order is a bijection of pages onto 1..n, every entry links to a page,
//! and the three views cannot disagree.

use std::collections::{BTreeMap, BTreeSet};

use contracts_ids::BookId;
use domain_document::{BlockId, FrontKind, FrontSlot, SectionTree, TocPolicy};
use domain_structure::{
    FrontLabels, PageBody, Part, TocEntry, TocRules, attach, build_type_a, section_id,
};
use domain_text::DisplayText;
use proptest::prelude::*;
use uuid::Uuid;

fn book() -> BookId {
    BookId::from_uuid(Uuid::from_u128(9))
}

fn labels() -> FrontLabels {
    FrontLabels {
        dedication: DisplayText::new("উৎসর্গ"),
        book_info: DisplayText::new("বই বিষয়ক তথ্য"),
    }
}

fn rules() -> TocRules {
    TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: Vec::new(),
    }
}

fn block(page: &str) -> BlockId {
    BlockId::derive(page, "/body/p", 0)
}

fn entry(n: usize, depth: u8) -> TocEntry {
    TocEntry {
        path: format!("/p/{n}"),
        title: DisplayText::new(&format!("শিরোনাম {n}")),
        depth,
    }
}

fn page_body(n: usize, has: bool) -> (String, PageBody) {
    let path = format!("/p/{n}");
    let body = if has {
        PageBody::Blocks(vec![block(&path)])
    } else {
        PageBody::Empty
    };
    (path, body)
}

/// A tree from `depths`, where `bodies[n]` says whether page `n` has content.
fn tree_of(depths: &[u8], bodies: &[bool]) -> SectionTree {
    let entries: Vec<TocEntry> = depths
        .iter()
        .enumerate()
        .map(|(n, depth)| entry(n, *depth))
        .collect();
    let mut tree = build_type_a(book(), &entries, &rules()).tree;
    let pages: BTreeMap<String, PageBody> = bodies
        .iter()
        .enumerate()
        .map(|(n, has)| page_body(n, *has))
        .collect();
    attach(&mut tree, pages);
    tree
}

/// A front slot with the id `n`; `title` is its own title, `blocks` its content.
fn slot(n: u128, kind: FrontKind, (title, has_blocks): (Option<&str>, bool)) -> FrontSlot {
    let blocks = if has_blocks {
        vec![block(&format!("front{n}"))]
    } else {
        Vec::new()
    };
    FrontSlot {
        id: contracts_ids::SectionId::from_uuid(Uuid::from_u128(n)),
        kind,
        title: title.map(DisplayText::new),
        blocks,
    }
}

#[test]
fn a_parent_with_a_body_links_to_it_and_one_without_links_to_its_first_page() {
    // 0 has a body and children 1, 2; 3 has no body and children 4 (empty), 5.
    let tree = tree_of(&[0, 1, 1, 0, 1, 1], &[true, true, true, false, false, true]);
    let nav = domain_structure::Navigation::from_tree(&tree, &labels());
    let rows: Vec<(String, usize)> = nav
        .nav()
        .iter()
        .map(|item| (item.title.as_str().to_owned(), item.depth))
        .collect();
    assert_eq!(rows.len(), 5, "the empty leaf 4 is not listed");
    let target = |n: usize| section_id(book(), &format!("/p/{n}"));
    let by_section = |n: usize| nav.nav().iter().find(|item| item.section == target(n));
    assert_eq!(by_section(0).map(|i| i.target), Some(target(0)));
    // Parent 3 has no body of its own: it is listed and links to its first page, 5.
    assert_eq!(by_section(3).map(|i| i.target), Some(target(5)));
    assert_eq!(by_section(4).map(|i| i.target), None);
    assert_eq!(nav.unlinked(), [target(4)]);
    assert_eq!(nav.pages(), [target(0), target(1), target(2), target(5)]);
}

#[test]
fn front_back_and_contents_follow_the_page_order() {
    let mut tree = tree_of(&[0, 0], &[true, true]);
    tree.back = tree.body.split_off(1);
    tree.front = vec![
        slot(1, FrontKind::BookInfo, (None, true)),
        slot(2, FrontKind::Dedication, (None, true)),
        slot(3, FrontKind::Named, (Some("ভূমিকা"), true)),
        slot(4, FrontKind::Unnamed, (None, true)),
        slot(5, FrontKind::Named, (Some("খালি"), false)),
    ];
    let nav = domain_structure::Navigation::from_tree(&tree, &labels());
    let titles: Vec<&str> = nav.nav().iter().map(|i| i.title.as_str()).collect();
    assert_eq!(
        titles,
        ["বই বিষয়ক তথ্য", "উৎসর্গ", "ভূমিকা", "শিরোনাম 0", "শিরোনাম 1"]
    );
    // The unnamed page is a page without an entry; the empty named slot is neither.
    assert_eq!(nav.pages().len(), 6);
    let contents: Vec<&str> = nav
        .contents_page()
        .iter()
        .map(|i| i.title.as_str())
        .collect();
    assert_eq!(
        contents,
        ["শিরোনাম 0"],
        "the contents page lists the body only"
    );
    assert_eq!(nav.nav().last().map(|i| i.part), Some(Part::Back));
}

#[test]
fn a_book_without_a_contents_page_still_has_navigation() {
    let mut tree = tree_of(&[0], &[true]);
    tree.toc = TocPolicy::Omit;
    let nav = domain_structure::Navigation::from_tree(&tree, &labels());
    assert_eq!(nav.contents_page().len(), 0);
    assert_eq!(nav.nav().len(), 1);
}

#[test]
fn an_empty_tree_has_no_entries_and_no_pages() {
    let tree = tree_of(&[], &[]);
    let nav = domain_structure::Navigation::from_tree(&tree, &labels());
    assert!(nav.nav().is_empty() && nav.pages().is_empty() && nav.unlinked().is_empty());
}

#[test]
fn a_deep_chain_of_empty_parents_links_to_the_one_page_at_the_bottom() {
    let depths: Vec<u8> = (0..6).collect();
    let mut bodies = vec![false; 5];
    bodies.push(true);
    let tree = tree_of(&depths, &bodies);
    let nav = domain_structure::Navigation::from_tree(&tree, &labels());
    let bottom = section_id(book(), "/p/5");
    assert_eq!(nav.nav().len(), 6);
    assert!(nav.nav().iter().all(|item| item.target == bottom));
    assert_eq!(nav.pages(), [bottom]);
}

proptest! {
    #[test]
    fn every_view_agrees_and_reading_order_is_a_bijection(
        shape in proptest::collection::vec((0_u8..4, any::<bool>()), 0..60),
        front in proptest::collection::vec((0_u8..4, any::<bool>()), 0..4),
    ) {
        let depths: Vec<u8> = shape.iter().map(|(d, _)| *d).collect();
        let bodies: Vec<bool> = shape.iter().map(|(_, b)| *b).collect();
        let mut tree = tree_of(&depths, &bodies);
        tree.front = front
            .iter()
            .enumerate()
            .map(|(n, (kind, has))| {
                let kind = match kind {
                    0 => FrontKind::Dedication,
                    1 => FrontKind::BookInfo,
                    2 => FrontKind::Named,
                    _ => FrontKind::Unnamed,
                };
                slot(100 + n as u128, kind, (Some("ক"), *has))
            })
            .collect();
        let nav = domain_structure::Navigation::from_tree(&tree, &labels());

        // pages: no repeats, so positions are a bijection onto 1..n
        let distinct: BTreeSet<_> = nav.pages().iter().collect();
        prop_assert_eq!(distinct.len(), nav.pages().len());
        for (index, page) in nav.pages().iter().enumerate() {
            prop_assert_eq!(nav.page_number(*page), Some(index + 1));
        }
        // one page per front slot and node with blocks
        let with_blocks = tree.nodes().iter().filter(|(_, n)| !n.own_blocks.is_empty()).count()
            + tree.front.iter().filter(|s| !s.blocks.is_empty()).count();
        prop_assert_eq!(nav.pages().len(), with_blocks);
        // every entry links to a page; targets never run backwards
        let mut last = 0;
        for item in nav.nav() {
            let at = nav.page_number(item.target);
            prop_assert!(at.is_some());
            let at = at.unwrap_or(0);
            prop_assert!(at >= last);
            last = at;
        }
        // play order is 1..n; ncx is the nav; the contents page is the body part of it
        let orders: Vec<u32> = nav.nav().iter().map(|i| i.play_order).collect();
        let expected: Vec<u32> = (1..=u32::try_from(orders.len()).unwrap_or(0)).collect();
        prop_assert_eq!(orders, expected);
        prop_assert_eq!(nav.ncx(), nav.nav());
        let body: Vec<_> = nav.nav().iter().filter(|i| i.part == Part::Body).collect();
        prop_assert_eq!(nav.contents_page(), body);
        // every node is either listed or unlinked, never both, never neither
        let listed: BTreeSet<_> = nav.nav().iter().map(|i| i.section).collect();
        for (_, node) in tree.nodes() {
            prop_assert!(listed.contains(&node.id) != nav.unlinked().contains(&node.id));
        }
    }
}
