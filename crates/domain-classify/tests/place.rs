//! From fates to slots and nodes: page order, titles, stable ids, and conservation of every
//! block through the tree and the drops (INV-ING-014, TST-ING-021).

mod common;

use common::{Failure, block, hints, lexicon, lexicons, prose, strong};
use contracts_ids::BookId;
use domain_classify::{
    BackLexicons, Context, Params, classify_back, classify_front, dispose, place_back, place_front,
};
use domain_document::{
    Block, BlockKind, Confidence, FrontKind, Ledger, ReasonCode, SectionTree, TocPolicy,
};
use domain_text::DisplayText;
use proptest::prelude::*;
use uuid::Uuid;

fn book() -> BookId {
    BookId::from_uuid(Uuid::from_u128(7))
}

fn context() -> Context<'static> {
    Context {
        params: Params::default(),
        linked_toc: false,
        elsewhere: &[],
    }
}

fn sure() -> Confidence {
    Confidence::new(1.0).unwrap_or(Confidence::NONE)
}

fn others(index: usize, total: usize) -> DisplayText {
    DisplayText::new(&format!("অন্যান্য {}/{}", index + 1, total))
}

fn front_tree(
    blocks: &[Block],
) -> Result<(SectionTree, Vec<(domain_document::BlockId, ReasonCode)>), Failure> {
    let decisions = classify_front(blocks, &lexicons()?, &hints())
        .ok_or("none")?
        .decisions;
    let disposed = dispose(blocks, &decisions, &context()).ok_or("mismatch")?;
    let placed = place_front(book(), blocks, &disposed);
    let tree = SectionTree {
        front: placed.items,
        toc: TocPolicy::Omit,
        body: Vec::new(),
        back: Vec::new(),
    };
    Ok((tree, placed.drops))
}

/// Every block is placed in the tree or dropped, and every drop points at a placed block.
fn conserved(
    blocks: &[Block],
    tree: &SectionTree,
    drops: &[(domain_document::BlockId, ReasonCode)],
) -> bool {
    let Ok(mut ledger) = Ledger::from_input(blocks.iter().map(|b| b.id)) else {
        return false;
    };
    let placed = tree.place_in(&mut ledger).is_ok();
    let dropped = drops
        .iter()
        .all(|(id, reason)| ledger.drop_block(*id, *reason).is_ok());
    placed && dropped && ledger.verify().is_ok()
}

#[test]
fn a_front_becomes_ordered_slots_and_every_block_is_accounted_for() -> Result<(), Failure> {
    let blocks = [
        prose(0, "বইয়ের নাম"),
        strong(1, "ভূমিকা"),
        prose(2, "এই বইটি লেখার কারণ অনেক"),
        prose(3, "লেখক: কেউ একজন"),
        strong(4, "উৎসর্গ"),
        prose(5, "মাকে"),
    ];
    let (tree, drops) = front_tree(&blocks)?;
    let kinds: Vec<FrontKind> = tree.front.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [FrontKind::BookInfo, FrontKind::Dedication, FrontKind::Named]
    );
    let named = tree.front.last().ok_or("no slot")?;
    assert_eq!(named.title.as_ref().map(DisplayText::as_str), Some("ভূমিকা"));
    // The heading is the title, not a block of the page.
    assert_eq!(named.blocks, [blocks[2].id]);
    assert!(drops.contains(&(blocks[1].id, ReasonCode::PromotedCopy)));
    assert!(drops.contains(&(blocks[0].id, ReasonCode::TitleAuthorEcho)));
    assert!(conserved(&blocks, &tree, &drops));
    assert_eq!(tree.validate(), []);
    Ok(())
}

#[test]
fn ids_are_stable_and_depend_on_the_book() -> Result<(), Failure> {
    let blocks = [strong(0, "ভূমিকা"), prose(1, "লেখা")];
    let ids = |tree: &SectionTree| tree.front.iter().map(|s| s.id).collect::<Vec<_>>();
    let (first, _) = front_tree(&blocks)?;
    let (again, _) = front_tree(&blocks)?;
    assert_eq!(ids(&first), ids(&again));
    let decisions = classify_front(&blocks, &lexicons()?, &hints())
        .ok_or("none")?
        .decisions;
    let disposed = dispose(&blocks, &decisions, &context()).ok_or("mismatch")?;
    let other = place_front(BookId::from_uuid(Uuid::from_u128(8)), &blocks, &disposed);
    assert_ne!(
        other.items.iter().map(|s| s.id).collect::<Vec<_>>(),
        ids(&first)
    );
    Ok(())
}

#[test]
fn a_back_region_becomes_nodes_titled_by_heading_or_label() -> Result<(), Failure> {
    let back_lexicons = BackLexicons {
        back_headings: lexicon("back", "লেখক পরিচিতি\n")?,
        chrome_phrases: lexicon("chrome", "শেয়ার করুন\n")?,
    };
    let blocks = [
        prose(0, "প্রথম অনামা অংশ"),
        block(1, BlockKind::Separator, ("", &[])),
        strong(2, "লেখক পরিচিতি"),
        prose(3, "তিনি ঢাকায় জন্মেছেন"),
        block(4, BlockKind::Separator, ("", &[])),
        prose(5, "দ্বিতীয় অনামা অংশ"),
    ];
    let decisions = classify_back(&blocks, &back_lexicons)
        .ok_or("none")?
        .decisions;
    let disposed = dispose(&blocks, &decisions, &context()).ok_or("mismatch")?;
    let placed = place_back(book(), (&blocks, &disposed), (&others, sure()));
    let titles: Vec<&str> = placed.items.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["অন্যান্য 1/2", "লেখক পরিচিতি", "অন্যান্য 2/2"]);
    let tree = SectionTree {
        front: Vec::new(),
        toc: TocPolicy::Omit,
        body: Vec::new(),
        back: placed.items,
    };
    assert_eq!(tree.validate(), []);
    assert!(conserved(&blocks, &tree, &placed.drops));
    Ok(())
}

const POOL: [&str; 7] = [
    "বইয়ের নাম",
    "লেখক: কেউ একজন",
    "উৎসর্গ",
    "ভূমিকা",
    "মাকে",
    "এই লাইনটি যথেষ্ট দীর্ঘ যাতে নকল ধরা পড়ে",
    "বুকমার্ক করুন",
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
    /// Whatever the region, the tree and the drops account for every block exactly once.
    #[test]
    fn every_block_is_conserved(blocks in region()) {
        let (tree, drops) = front_tree(&blocks).map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert!(conserved(&blocks, &tree, &drops));
        prop_assert_eq!(tree.validate(), vec![]);
    }
}
