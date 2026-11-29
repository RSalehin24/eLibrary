//! Gives the leaves of a skeleton their blocks (structure README, rule 3): a page's blocks become
//! the own blocks of its node; an empty page is recorded as empty at source, never left silent.

use std::collections::BTreeMap;

use domain_document::{BlockId, EmptyReason, Node, SectionTree, SourceRef};

/// What a scraped page holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageBody {
    Blocks(Vec<BlockId>),
    /// The source page has no content.
    Empty,
}

/// Attaches the pages by source path; returns the paths no node asked for.
pub fn attach(tree: &mut SectionTree, mut pages: BTreeMap<String, PageBody>) -> Vec<String> {
    let mut stack: Vec<&mut Node> = tree.body.iter_mut().chain(tree.back.iter_mut()).collect();
    while let Some(node) = stack.pop() {
        give(node, &mut pages);
        stack.extend(node.children.iter_mut());
    }
    pages.into_keys().collect()
}

fn give(node: &mut Node, pages: &mut BTreeMap<String, PageBody>) {
    let SourceRef::Toc { path } = &node.source else {
        return;
    };
    match pages.remove(path) {
        Some(PageBody::Blocks(blocks)) => node.own_blocks = blocks,
        Some(PageBody::Empty) => node.empty = Some(EmptyReason::EmptyAtSource),
        None => {}
    }
}
