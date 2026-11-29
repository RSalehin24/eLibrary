//! The section tree (structure README): the book's reading order and nesting in one value, from
//! which the table of contents and the navigation are both produced (INV-ING-015). The validators
//! here are pure and iterative, so a hostile tree cannot overflow the stack before it is rejected.

use std::collections::BTreeSet;

use contracts_ids::SectionId;
use domain_text::DisplayText;

use crate::{BlockId, Ledger, LedgerError, Location};

/// Deepest nesting of a section tree (structure README, "Invariants checked").
pub const MAX_DEPTH: usize = 6;
/// Most nodes in one tree.
pub const MAX_NODES: usize = 5_000;

/// A confidence between 0 and 1.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Confidence(f64);

impl Confidence {
    /// No confidence at all.
    pub const NONE: Self = Self(0.0);

    /// `None` for a value outside 0 to 1 or not a number.
    #[must_use]
    pub fn new(value: f64) -> Option<Self> {
        (0.0..=1.0).contains(&value).then_some(Self(value))
    }

    #[must_use]
    pub fn get(self) -> f64 {
        self.0
    }
}

/// Why a decision was made: the blocks it rests on, the rule and how sure it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Evidence {
    pub block_ids: Vec<BlockId>,
    pub extractor: String,
    pub rule_id: String,
    pub confidence: Confidence,
}

/// Where a node comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRef {
    /// A lesson or topic of the source's own table of contents, by canonical URL path.
    Toc { path: String },
    /// A boundary inferred from the content, by a hash of the evidence.
    Inferred { boundary_hash: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Part,
    Chapter,
    Section,
}

/// Why a leaf has no blocks of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReason {
    /// The source page is empty.
    EmptyAtSource,
}

/// One section of the book.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: SectionId,
    pub title: DisplayText,
    pub kind: SectionKind,
    pub children: Vec<Node>,
    pub own_blocks: Vec<BlockId>,
    pub source: SourceRef,
    pub evidence: Vec<Evidence>,
    /// Required for a leaf without blocks.
    pub empty: Option<EmptyReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontKind {
    Dedication,
    BookInfo,
    /// A titled front section.
    Named,
    /// Front prose between separators; shown without a heading.
    Unnamed,
}

/// A page before the body: dedication, book info or a front section.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontSlot {
    pub id: SectionId,
    pub kind: FrontKind,
    pub title: Option<DisplayText>,
    pub blocks: Vec<BlockId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TocPolicy {
    /// The contents page and the navigation are built from the tree.
    FromTree,
    /// The book has no contents page.
    Omit,
}

/// The whole structure of one book.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionTree {
    pub front: Vec<FrontSlot>,
    pub toc: TocPolicy,
    pub body: Vec<Node>,
    pub back: Vec<Node>,
}

/// What a validator found wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeIssue {
    TooDeep(SectionId),
    TooManyNodes(usize),
    DuplicateSectionId(SectionId),
    /// A block is the own block of two places.
    SharedBlock(BlockId),
    /// A leaf without blocks and without a reason.
    EmptyLeaf(SectionId),
    /// An inferred node with no evidence.
    InferredWithoutEvidence(SectionId),
}

/// Every node of `roots`, parents before children, siblings in order, with its depth (1 for a
/// root). Iterative.
fn walk(roots: &[Node]) -> Vec<(usize, &Node)> {
    let mut stack: Vec<(usize, &Node)> = roots.iter().rev().map(|node| (1, node)).collect();
    let mut order = Vec::new();
    while let Some((depth, node)) = stack.pop().filter(|_| order.len() <= MAX_NODES) {
        order.push((depth, node));
        stack.extend(node.children.iter().rev().map(|child| (depth + 1, child)));
    }
    order
}

impl SectionTree {
    /// Every node of the body and then of the back matter, in reading order, with its depth.
    #[must_use]
    pub fn nodes(&self) -> Vec<(usize, &Node)> {
        let mut all = walk(&self.body);
        all.extend(walk(&self.back));
        all
    }

    /// Every block id in reading order: front pages, then body, then back matter.
    #[must_use]
    pub fn reading_order(&self) -> Vec<BlockId> {
        let front = self
            .front
            .iter()
            .flat_map(|slot| slot.blocks.iter().copied());
        let nodes = self.nodes();
        let rest = nodes
            .iter()
            .flat_map(|(_, node)| node.own_blocks.iter().copied());
        front.chain(rest).collect()
    }

    /// Checks the structure README's validators: depth, size, unique ids, no block twice, no
    /// silent empty leaf, evidence for every inferred node. Empty when the tree is sound.
    #[must_use]
    pub fn validate(&self) -> Vec<TreeIssue> {
        validate_tree(self)
    }

    /// Places every block of the tree in `ledger` at its section and position.
    ///
    /// # Errors
    /// A block the ledger does not know or already accounts for.
    pub fn place_in(&self, ledger: &mut Ledger) -> Result<(), LedgerError> {
        let fronts = self.front.iter().map(|slot| (slot.id, &slot.blocks));
        let nodes = self.nodes();
        let owned = nodes.iter().map(|(_, node)| (node.id, &node.own_blocks));
        fronts
            .chain(owned)
            .try_for_each(|(id, blocks)| place_all(ledger, id, blocks))
    }
}

fn validate_tree(tree: &SectionTree) -> Vec<TreeIssue> {
    let nodes = tree.nodes();
    let too_many = (nodes.len() > MAX_NODES).then_some(TreeIssue::TooManyNodes(nodes.len()));
    let mut issues: Vec<TreeIssue> = too_many.into_iter().collect();
    issues.extend(depth_issues(&nodes));
    issues.extend(id_issues(tree, &nodes));
    issues.extend(block_issues(tree));
    issues.extend(node_issues(&nodes));
    issues
}

fn place_all(
    ledger: &mut Ledger,
    section: SectionId,
    blocks: &[BlockId],
) -> Result<(), LedgerError> {
    for (index, block) in blocks.iter().enumerate() {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        ledger.place(*block, Location { section, index })?;
    }
    Ok(())
}

fn depth_issues(nodes: &[(usize, &Node)]) -> Vec<TreeIssue> {
    nodes
        .iter()
        .filter(|(depth, _)| *depth > MAX_DEPTH)
        .map(|(_, node)| TreeIssue::TooDeep(node.id))
        .collect()
}

fn id_issues(tree: &SectionTree, nodes: &[(usize, &Node)]) -> Vec<TreeIssue> {
    let ids = tree
        .front
        .iter()
        .map(|slot| slot.id)
        .chain(nodes.iter().map(|(_, node)| node.id));
    let mut seen = BTreeSet::new();
    ids.filter(|id| !seen.insert(id.to_string()))
        .map(TreeIssue::DuplicateSectionId)
        .collect()
}

fn block_issues(tree: &SectionTree) -> Vec<TreeIssue> {
    let mut seen = BTreeSet::new();
    tree.reading_order()
        .into_iter()
        .filter(|block| !seen.insert(*block))
        .map(TreeIssue::SharedBlock)
        .collect()
}

fn node_issues(nodes: &[(usize, &Node)]) -> Vec<TreeIssue> {
    nodes
        .iter()
        .filter_map(|(_, node)| single_node_issues(node))
        .collect()
}

fn single_node_issues(node: &Node) -> Option<TreeIssue> {
    let silent_empty =
        node.children.is_empty() && node.own_blocks.is_empty() && node.empty.is_none();
    let unexplained = matches!(node.source, SourceRef::Inferred { .. }) && node.evidence.is_empty();
    match (silent_empty, unexplained) {
        (true, _) => Some(TreeIssue::EmptyLeaf(node.id)),
        (false, true) => Some(TreeIssue::InferredWithoutEvidence(node.id)),
        (false, false) => None,
    }
}
