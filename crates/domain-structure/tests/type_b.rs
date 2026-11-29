//! Type B: boundaries inferred on a single page, each with its evidence; inconsistent candidates
//! become an ambiguity, never a tree (REQ-ING-017, INV-ING-017).

use contracts_ids::BookId;
use domain_document::{
    Block, BlockKind, HeadingLevel, Ledger, Mark, Origin, PageRef, SourceRef, TreeIssue,
};
use domain_html::{Profile, SafeHtml, sanitize};
use domain_structure::{
    Ambiguity, Problem, Signal, TypeB, TypeBInput, TypeBRules, build_type_b, score_blocks,
};
use domain_text::DisplayText;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn book() -> BookId {
    BookId::from_uuid(Uuid::from_u128(3))
}

fn html(text: &str) -> SafeHtml {
    sanitize(Profile::Preview, &format!("<p>{text}</p>")).unwrap_or_else(|_| unreachable!())
}

fn block(n: u32, kind: BlockKind, (text, marks): (&str, &[Mark])) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: "/book".to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("body>*[{n}]"),
        ordinal: n,
    };
    let mut block = Block::new(origin, kind, (DisplayText::new(text), html(text)));
    block.marks = marks.iter().fold(block.marks, |m, mark| m.with(*mark));
    block
}

fn heading(n: u32, level: u8, text: &str) -> Block {
    let level = HeadingLevel::new(level).unwrap_or_else(|| unreachable!());
    block(n, BlockKind::Heading { level }, (text, &[]))
}

fn prose(n: u32, words: usize) -> Block {
    block(n, BlockKind::Paragraph, (&"শব্দ ".repeat(words), &[]))
}

fn run(blocks: &[Block]) -> TypeB {
    let title = DisplayText::new("বইয়ের নাম");
    build_type_b(
        &TypeBInput {
            book: book(),
            title: &title,
            blocks,
        },
        &TypeBRules::default(),
    )
}

fn tree_of(blocks: &[Block]) -> Result<domain_document::SectionTree, Failure> {
    match run(blocks) {
        TypeB::Tree(tree) => Ok(tree),
        TypeB::Ambiguous(a) => Err(format!("unexpected ambiguity: {a:?}").into()),
    }
}

fn ambiguity_of(blocks: &[Block]) -> Result<Ambiguity, Failure> {
    match run(blocks) {
        TypeB::Ambiguous(a) => Ok(a),
        TypeB::Tree(_) => Err("a tree was built where an ambiguity was expected".into()),
    }
}

#[test]
fn headings_split_the_page_and_levels_set_the_depth() -> Result<(), Failure> {
    let blocks = [
        heading(0, 2, "প্রথম খণ্ড"),
        prose(1, 30),
        heading(2, 3, "ক"),
        prose(3, 30),
        heading(4, 3, "খ"),
        prose(5, 30),
        heading(6, 2, "দ্বিতীয় খণ্ড"),
        prose(7, 30),
    ];
    let tree = tree_of(&blocks)?;
    let titles: Vec<(&str, Vec<&str>)> = tree
        .body
        .iter()
        .map(|n| {
            (
                n.title.as_str(),
                n.children.iter().map(|c| c.title.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        titles,
        [("প্রথম খণ্ড", vec!["ক", "খ"]), ("দ্বিতীয় খণ্ড", vec![])]
    );
    assert!(tree.validate().is_empty(), "{:?}", tree.validate());
    Ok(())
}

#[test]
fn every_inferred_node_names_its_rule_and_its_block() -> Result<(), Failure> {
    let blocks = [
        heading(0, 2, "এক"),
        prose(1, 30),
        heading(2, 3, "ক"),
        prose(3, 30),
    ];
    let tree = tree_of(&blocks)?;
    // every inferred node has evidence naming its rule and block
    for (_, node) in tree.nodes() {
        assert!(matches!(node.source, SourceRef::Inferred { .. }));
        assert_eq!(
            node.evidence.first().map(|e| e.rule_id.as_str()),
            Some("type_b.heading")
        );
    }
    Ok(())
}

#[test]
fn conservation_holds_and_the_heading_stays_in_its_section() -> Result<(), Failure> {
    let blocks = [
        heading(0, 1, "এক"),
        prose(1, 20),
        heading(2, 1, "দুই"),
        prose(3, 20),
    ];
    let tree = tree_of(&blocks)?;
    let ids: Vec<_> = blocks.iter().map(|b| b.id).collect();
    let mut ledger = Ledger::from_input(ids).unwrap_or_else(|_| unreachable!());
    assert!(tree.place_in(&mut ledger).is_ok());
    assert!(ledger.verify().is_ok());
    assert_eq!(tree.body.first().map(|n| n.own_blocks.len()), Some(2));
    Ok(())
}

#[test]
fn text_before_the_first_boundary_is_an_opening_section_with_its_own_evidence()
-> Result<(), Failure> {
    let blocks = [prose(0, 20), heading(1, 1, "এক"), prose(2, 20)];
    let tree = tree_of(&blocks)?;
    assert_eq!(tree.body.len(), 2);
    let lead = tree.body.first();
    assert_eq!(lead.map(|n| n.title.as_str()), Some("বইয়ের নাম"));
    assert_eq!(
        lead.and_then(|n| n.evidence.first())
            .map(|e| e.rule_id.as_str()),
        Some("type_b.lead_in")
    );
    Ok(())
}

#[test]
fn a_page_with_no_boundary_is_one_chapter_titled_with_the_book() -> Result<(), Failure> {
    let tree = tree_of(&[prose(0, 20), prose(1, 20)])?;
    assert_eq!(tree.body.len(), 1);
    assert_eq!(tree.body.first().map(|n| n.own_blocks.len()), Some(2));
    assert_eq!(tree_of(&[])?.body.len(), 0);
    Ok(())
}

#[test]
fn bengali_markers_dotted_titles_and_strong_lines_are_boundaries() -> Result<(), Failure> {
    let strong = block(
        4,
        BlockKind::Paragraph,
        ("তৃতীয় পরিচ্ছেদ", &[Mark::StrongOnly]),
    );
    let blocks = [
        block(0, BlockKind::Paragraph, ("১। সূচনা", &[])),
        prose(1, 30),
        block(2, BlockKind::Paragraph, (". মধ্যভাগ .", &[])),
        prose(3, 30),
        strong,
        prose(5, 30),
    ];
    let scored = score_blocks(&blocks, &TypeBRules::default().boundary);
    let at = |i: usize| scored.iter().find(|s| s.index == i);
    assert_eq!(at(0).map(|s| s.score), Some(2));
    assert_eq!(at(2).map(|s| s.score), Some(3));
    assert_eq!(
        at(4).map(|s| s.signals.clone()),
        Some(vec![Signal::ShortStrong, Signal::OrdinalMarker])
    );
    assert_eq!(at(0).and_then(|s| s.marker), Some(1));
    // the lone marker at score 2 is below the threshold of 3; only the dotted title and the
    // strong ordinal (score 4) are accepted
    let tree = tree_of(&blocks)?;
    let titles: Vec<&str> = tree.body.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["বইয়ের নাম", "মধ্যভাগ", "তৃতীয় পরিচ্ছেদ"]);
    Ok(())
}

#[test]
fn a_run_of_linked_lines_is_a_contents_list_not_boundaries() -> Result<(), Failure> {
    let linked = |n: u32, text: &str| {
        block(
            n,
            BlockKind::Heading {
                level: HeadingLevel::new(2).unwrap_or_else(|| unreachable!()),
            },
            (text, &[Mark::HasLink]),
        )
    };
    let blocks = [linked(0, "ক"), linked(1, "খ"), linked(2, "গ"), prose(3, 30)];
    let scored = score_blocks(&blocks, &TypeBRules::default().boundary);
    assert!(
        scored
            .iter()
            .all(|s| s.score == 0 && s.signals.contains(&Signal::InLinkList))
    );
    assert_eq!(tree_of(&blocks)?.body.len(), 1);
    Ok(())
}

#[test]
fn chapter_numbers_that_do_not_rise_are_an_ambiguity_with_the_evidence() -> Result<(), Failure> {
    let blocks = [
        heading(0, 2, "অধ্যায় ১"),
        prose(1, 30),
        heading(2, 2, "অধ্যায় ৩"),
        prose(3, 30),
        heading(4, 2, "অধ্যায় ২"),
        prose(5, 30),
    ];
    let a = ambiguity_of(&blocks)?;
    assert_eq!(a.problems, [Problem::MarkerOrder { index: 4 }]);
    assert_eq!(a.accepted.len(), 3);
    Ok(())
}

#[test]
fn a_segment_far_from_the_median_length_is_an_ambiguity() -> Result<(), Failure> {
    let mut blocks = Vec::new();
    for (n, words) in [(0_u32, 30_usize), (2, 30), (4, 30), (6, 3000)] {
        blocks.push(heading(n, 2, "শিরোনাম"));
        blocks.push(prose(n + 1, words));
    }
    assert_eq!(
        ambiguity_of(&blocks)?.problems,
        [Problem::SegmentTooLong { index: 6 }]
    );
    Ok(())
}

#[test]
fn identical_inferred_titles_get_suffixes_and_the_result_is_deterministic() -> Result<(), Failure> {
    let blocks = [
        heading(0, 2, "অধ্যায়"),
        prose(1, 30),
        heading(2, 2, "অধ্যায়"),
        prose(3, 30),
    ];
    let first = run(&blocks);
    assert_eq!(first, run(&blocks));
    let tree = tree_of(&blocks)?;
    let titles: Vec<&str> = tree.body.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["অধ্যায়", "অধ্যায় (২)"]);
    assert!(
        tree.validate()
            .iter()
            .all(|i| !matches!(i, TreeIssue::InferredWithoutEvidence(_)))
    );
    Ok(())
}
