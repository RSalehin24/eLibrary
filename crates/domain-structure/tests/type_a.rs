//! Type A structure: the source contents become a tree skeleton, pages attach to it, and the
//! result passes the validators and the conservation ledger (REQ-ING-016; INV-ING-014, 016).

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_document::{BlockId, Ledger, Node, SectionTree, TreeIssue};
use domain_structure::{
    ExcludedReason, PageBody, TocEntry, TocRules, TypeA, attach, build_type_a, section_id,
};
use domain_text::DisplayText;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn book() -> BookId {
    BookId::from_uuid(Uuid::from_u128(7))
}

fn rules() -> TocRules {
    TocRules {
        chapter_prefixes: vec!["/lessons/".to_owned(), "/topic/".to_owned()],
        cross_reference_prefixes: vec!["/books/".to_owned()],
    }
}

fn entry(path: &str, title: &str, depth: u8) -> TocEntry {
    TocEntry {
        path: path.to_owned(),
        title: DisplayText::new(title),
        depth,
    }
}

fn paths(nodes: &[Node]) -> Vec<(String, Vec<String>)> {
    let path = |node: &Node| match &node.source {
        domain_document::SourceRef::Toc { path } => path.clone(),
        domain_document::SourceRef::Inferred { .. } => String::new(),
    };
    nodes
        .iter()
        .map(|node| (path(node), node.children.iter().map(path).collect()))
        .collect()
}

fn built(entries: &[TocEntry]) -> TypeA {
    build_type_a(book(), entries, &rules())
}

#[test]
fn entries_nest_by_depth_and_get_stable_ids() {
    let toc = [
        entry("/lessons/1", "এক", 0),
        entry("/topic/1a", "এক-ক", 1),
        entry("/topic/1b", "এক-খ", 1),
        entry("/lessons/2", "দুই", 0),
        entry("/topic/2a", "দুই-ক", 1),
    ];
    let result = built(&toc);
    let shape = paths(&result.tree.body);
    assert_eq!(
        shape,
        vec![
            (
                "/lessons/1".to_owned(),
                vec!["/topic/1a".to_owned(), "/topic/1b".to_owned()]
            ),
            ("/lessons/2".to_owned(), vec!["/topic/2a".to_owned()]),
        ]
    );
    assert_eq!(
        result.tree.body.first().map(|n| n.id),
        Some(section_id(book(), "/lessons/1"))
    );
    assert_eq!(built(&toc), result);
}

#[test]
fn cross_references_foreign_paths_and_repeats_are_excluded_and_recorded() {
    let toc = [
        entry("/lessons/1", "এক", 0),
        entry("/books/other", "অন্য বই", 0),
        entry("/about", "পরিচিতি", 0),
        entry("/lessons/1", "এক আবার", 0),
    ];
    let result = built(&toc);
    let reasons: Vec<ExcludedReason> = result.excluded.iter().map(|e| e.reason).collect();
    assert_eq!(
        reasons,
        [
            ExcludedReason::CrossReference,
            ExcludedReason::NotAChapter,
            ExcludedReason::RepeatedPage
        ]
    );
    assert_eq!(result.tree.body.len(), 1);
}

#[test]
fn a_depth_jump_nests_one_level_only() {
    let result = built(&[entry("/lessons/1", "এক", 0), entry("/topic/x", "ক", 3)]);
    let shape = paths(&result.tree.body);
    assert_eq!(
        shape,
        vec![("/lessons/1".to_owned(), vec!["/topic/x".to_owned()])]
    );
    let first = built(&[entry("/topic/y", "খ", 2)]);
    assert_eq!(first.tree.body.len(), 1);
}

#[test]
fn identical_sibling_titles_get_bengali_numbered_suffixes_but_other_parents_do_not() {
    let toc = [
        entry("/lessons/1", "অধ্যায়", 0),
        entry("/topic/a", "ভূমিকা", 1),
        entry("/lessons/2", "অধ্যায়", 0),
        entry("/topic/b", "ভূমিকা", 1),
        entry("/lessons/3", "অধ্যায়", 0),
    ];
    let result = built(&toc);
    let titles: Vec<&str> = result.tree.body.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["অধ্যায়", "অধ্যায় (২)", "অধ্যায় (৩)"]);
    let child = |n: usize| {
        result
            .tree
            .body
            .get(n)
            .and_then(|p| p.children.first())
            .map(|c| c.title.as_str())
    };
    assert_eq!((child(0), child(1)), (Some("ভূমিকা"), Some("ভূমিকা")));
}

fn blocks(range: std::ops::Range<u32>) -> PageBody {
    PageBody::Blocks(range.map(|n| BlockId::derive("page", "p", n)).collect())
}

fn two_chapter_tree() -> SectionTree {
    let toc = [
        entry("/lessons/1", "এক", 0),
        entry("/topic/1a", "এক-ক", 1),
        entry("/lessons/2", "দুই", 0),
    ];
    built(&toc).tree
}

#[test]
fn attaching_pages_gives_a_sound_tree_and_a_conserved_ledger() -> Result<(), Failure> {
    let mut tree = two_chapter_tree();
    let pages = BTreeMap::from([
        ("/lessons/1".to_owned(), blocks(0..2)),
        ("/topic/1a".to_owned(), blocks(2..4)),
        ("/lessons/2".to_owned(), PageBody::Empty),
        ("/lessons/99".to_owned(), blocks(9..10)),
    ]);
    let unused = attach(&mut tree, pages);
    assert_eq!(unused, ["/lessons/99"]);
    assert_eq!(tree.validate(), Vec::new());
    let mut ledger = Ledger::from_input((0..4).map(|n| BlockId::derive("page", "p", n)))?;
    tree.place_in(&mut ledger)?;
    assert_eq!(ledger.verify(), Ok(()));
    Ok(())
}

#[test]
fn a_leaf_whose_page_never_arrived_is_an_empty_leaf_issue() {
    let mut tree = two_chapter_tree();
    attach(
        &mut tree,
        BTreeMap::from([("/topic/1a".to_owned(), blocks(0..1))]),
    );
    let issues = tree.validate();
    assert_eq!(
        issues,
        vec![TreeIssue::EmptyLeaf(section_id(book(), "/lessons/2"))]
    );
}

#[test]
fn a_toc_longer_than_a_tree_may_be_is_cut_and_recorded() {
    let toc: Vec<TocEntry> = (0..5_100)
        .map(|n| entry(&format!("/lessons/{n}"), "ক", 0))
        .collect();
    let result = built(&toc);
    assert!(
        result
            .excluded
            .iter()
            .all(|e| e.reason == ExcludedReason::BeyondLimit)
    );
    assert_eq!(result.tree.body.len() + result.excluded.len(), 5_100);
    assert!(
        result
            .tree
            .validate()
            .iter()
            .any(|i| matches!(i, TreeIssue::TooManyNodes(_)))
    );
}
