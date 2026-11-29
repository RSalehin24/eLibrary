//! The section tree validators and the hand-over to the conservation ledger (structure README,
//! "Invariants checked"; INV-ING-014, 015, 016, 017).

use contracts_ids::SectionId;
use domain_document::{
    BlockId, Confidence, EmptyReason, Evidence, FrontKind, FrontSlot, Ledger, MAX_DEPTH, MAX_NODES,
    Node, SectionKind, SectionTree, SourceRef, TocPolicy, TreeIssue,
};
use domain_text::DisplayText;
use uuid::Uuid;

fn section(n: u128) -> SectionId {
    SectionId::from_uuid(Uuid::from_u128(n))
}

fn block(n: u32) -> BlockId {
    BlockId::derive("page", "p", n)
}

fn node(n: u128, blocks: &[u32], children: Vec<Node>) -> Node {
    Node {
        id: section(n),
        title: DisplayText::new("অধ্যায়"),
        kind: SectionKind::Chapter,
        children,
        own_blocks: blocks.iter().map(|b| block(*b)).collect(),
        source: SourceRef::Toc {
            path: format!("/lessons/{n}"),
        },
        evidence: Vec::new(),
        empty: None,
    }
}

fn tree(body: Vec<Node>) -> SectionTree {
    SectionTree {
        front: Vec::new(),
        toc: TocPolicy::FromTree,
        body,
        back: Vec::new(),
    }
}

#[test]
fn a_sound_tree_has_no_issue_and_reading_order_is_parent_body_then_children() {
    let mut sound = tree(vec![
        node(
            1,
            &[0, 1],
            vec![node(2, &[2], vec![]), node(3, &[3], vec![])],
        ),
        node(4, &[4], vec![]),
    ]);
    sound.front.push(FrontSlot {
        id: section(10),
        kind: FrontKind::Dedication,
        title: None,
        blocks: vec![block(9)],
    });
    sound.back.push(node(5, &[5], vec![]));
    assert_eq!(sound.validate(), Vec::new());
    let expected: Vec<BlockId> = [9, 0, 1, 2, 3, 4, 5].iter().map(|n| block(*n)).collect();
    assert_eq!(sound.reading_order(), expected);
}

#[test]
fn placing_a_sound_tree_conserves_every_block() -> Result<(), Box<dyn std::error::Error>> {
    let sound = tree(vec![node(1, &[0, 1], vec![node(2, &[2], vec![])])]);
    let mut ledger = Ledger::from_input((0..4).map(block))?;
    sound.place_in(&mut ledger)?;
    let failure = ledger.verify().err().map(|f| f.missing);
    assert_eq!(failure, Some(vec![block(3)]));
    Ok(())
}

#[test]
fn too_deep_and_too_wide_trees_are_flagged() {
    let mut chain = node(1, &[0], vec![]);
    for n in 2..=7 {
        chain = node(n, &[u32::try_from(n).unwrap_or(0)], vec![chain]);
    }
    let issues = tree(vec![chain]).validate();
    assert!(issues.contains(&TreeIssue::TooDeep(section(1))));
    assert_eq!(MAX_DEPTH, 6);
    let wide: Vec<Node> = (0..=MAX_NODES as u128)
        .map(|n| node(n + 100, &[0], vec![]))
        .collect();
    let issues = tree(wide).validate();
    assert!(
        issues
            .iter()
            .any(|issue| matches!(issue, TreeIssue::TooManyNodes(_)))
    );
}

#[test]
fn repeated_ids_and_shared_blocks_are_flagged() {
    let issues = tree(vec![node(1, &[0], vec![]), node(1, &[0], vec![])]).validate();
    assert!(issues.contains(&TreeIssue::DuplicateSectionId(section(1))));
    assert!(issues.contains(&TreeIssue::SharedBlock(block(0))));
}

#[test]
fn a_silent_empty_leaf_and_an_inferred_node_without_evidence_are_flagged()
-> Result<(), Box<dyn std::error::Error>> {
    let silent = node(1, &[], vec![]);
    let mut explained = node(2, &[], vec![]);
    explained.empty = Some(EmptyReason::EmptyAtSource);
    let mut guessed = node(3, &[3], vec![]);
    guessed.source = SourceRef::Inferred {
        boundary_hash: "h".to_owned(),
    };
    let issues = tree(vec![silent, explained, guessed.clone()]).validate();
    assert_eq!(
        issues,
        vec![
            TreeIssue::EmptyLeaf(section(1)),
            TreeIssue::InferredWithoutEvidence(section(3))
        ]
    );
    guessed.evidence.push(Evidence {
        block_ids: vec![block(3)],
        extractor: "heading".to_owned(),
        rule_id: "boundary.h1".to_owned(),
        confidence: Confidence::new(0.9).ok_or("confidence")?,
    });
    assert_eq!(tree(vec![guessed]).validate(), Vec::new());
    Ok(())
}

#[test]
fn a_parent_with_children_needs_no_blocks_of_its_own() {
    let parent = node(1, &[], vec![node(2, &[0], vec![])]);
    assert_eq!(tree(vec![parent]).validate(), Vec::new());
}

#[test]
fn confidence_is_between_zero_and_one() {
    assert!(Confidence::new(-0.1).is_none());
    assert!(Confidence::new(1.1).is_none());
    assert!(Confidence::new(f64::NAN).is_none());
    assert_eq!(Confidence::new(0.5).map(Confidence::get), Some(0.5));
}
