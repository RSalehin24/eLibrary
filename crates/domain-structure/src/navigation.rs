//! The one function that produces the contents page, the nav document and the NCX from the
//! section tree (structure README; REQ-ING-015, INV-ING-015). All three are views of one
//! [`Navigation`] value, so they cannot disagree.
//!
//! A node with its own blocks is a page and links to itself. A node with children and no body is
//! still listed and links to its first descendant page (structure README, Type A rule 3); a node
//! with no page anywhere beneath it has nothing to link to, so it is recorded in `unlinked`
//! instead of being listed with a link that would not resolve.

use contracts_ids::SectionId;
use domain_document::{FrontKind, MAX_NODES, Node, SectionTree, TocPolicy};
use domain_text::DisplayText;

/// The labels of front pages that have no title of their own, in the book's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontLabels {
    pub dedication: DisplayText,
    pub book_info: DisplayText,
}

/// Which part of the book an entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Front,
    Body,
    Back,
}

/// One entry of the navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavItem {
    /// The tree node or front slot the entry stands for.
    pub section: SectionId,
    /// The page the entry links to: itself, or its first descendant page.
    pub target: SectionId,
    pub title: DisplayText,
    /// 1 for a top-level entry.
    pub depth: usize,
    pub part: Part,
    /// 1-based position in the nav document, the NCX `playOrder`.
    pub play_order: u32,
}

/// The navigation of one book, built once from its tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Navigation {
    items: Vec<NavItem>,
    pages: Vec<SectionId>,
    unlinked: Vec<SectionId>,
    contents: bool,
}

/// A node in reading order with what the producer needs from it.
struct Flat<'a> {
    depth: usize,
    node: &'a Node,
    part: Part,
}

/// Every node of `roots`, parents before children, with its depth. Iterative, and stops after
/// `MAX_NODES + 1` nodes so a hostile tree cannot make the work unbounded.
fn flatten<'a>(roots: &'a [Node], part: Part, out: &mut Vec<Flat<'a>>) {
    let mut stack: Vec<(usize, &Node)> = roots.iter().rev().map(|node| (1, node)).collect();
    while let Some((depth, node)) = stack.pop().filter(|_| out.len() <= MAX_NODES) {
        out.push(Flat { depth, node, part });
        stack.extend(node.children.iter().rev().map(|child| (depth + 1, child)));
    }
}

/// The first page at or below `flat[at]`: the node itself when it has blocks, else the first
/// descendant that has some. Descendants are the entries after `at` that are deeper.
fn page_for(flat: &[Flat<'_>], at: usize) -> Option<SectionId> {
    let this = flat.get(at)?;
    flat.iter()
        .skip(at)
        .enumerate()
        .take_while(|(offset, below)| *offset == 0 || below.depth > this.depth)
        .map(|(_, below)| below.node)
        .find(|node| !node.own_blocks.is_empty())
        .map(|node| node.id)
}

/// What one part of the tree contributes: entries, pages and nodes with no page.
#[derive(Default)]
struct Contribution {
    items: Vec<NavItem>,
    pages: Vec<SectionId>,
    unlinked: Vec<SectionId>,
}

fn front_title(
    kind: FrontKind,
    own: Option<&DisplayText>,
    labels: &FrontLabels,
) -> Option<DisplayText> {
    match kind {
        FrontKind::Dedication => Some(labels.dedication.clone()),
        FrontKind::BookInfo => Some(labels.book_info.clone()),
        FrontKind::Named => own.cloned(),
        FrontKind::Unnamed => None,
    }
}

fn front_part(tree: &SectionTree, labels: &FrontLabels) -> Contribution {
    let mut out = Contribution::default();
    for slot in tree.front.iter().filter(|slot| !slot.blocks.is_empty()) {
        out.pages.push(slot.id);
        let title = front_title(slot.kind, slot.title.as_ref(), labels);
        out.items.extend(title.map(|title| NavItem {
            section: slot.id,
            target: slot.id,
            title,
            depth: 1,
            part: Part::Front,
            play_order: 0,
        }));
    }
    out
}

fn tree_part(tree: &SectionTree) -> Contribution {
    let mut flat: Vec<Flat<'_>> = Vec::new();
    flatten(&tree.body, Part::Body, &mut flat);
    flatten(&tree.back, Part::Back, &mut flat);
    let mut out = Contribution::default();
    out.pages.extend(
        flat.iter()
            .filter(|entry| !entry.node.own_blocks.is_empty())
            .map(|entry| entry.node.id),
    );
    for (at, entry) in flat.iter().enumerate() {
        match page_for(&flat, at) {
            Some(target) => out.items.push(nav_item(entry, target)),
            None => out.unlinked.push(entry.node.id),
        }
    }
    out
}

fn nav_item(entry: &Flat<'_>, target: SectionId) -> NavItem {
    NavItem {
        section: entry.node.id,
        target,
        title: entry.node.title.clone(),
        depth: entry.depth,
        part: entry.part,
        play_order: 0,
    }
}

impl Navigation {
    /// Produces the navigation of `tree`. `labels` title the dedication and book information
    /// pages; an unnamed front page has no heading and is a page but not an entry.
    #[must_use]
    pub fn from_tree(tree: &SectionTree, labels: &FrontLabels) -> Self {
        let front = front_part(tree, labels);
        let rest = tree_part(tree);
        let mut items = front.items;
        items.extend(rest.items);
        number(&mut items);
        let mut pages = front.pages;
        pages.extend(rest.pages);
        Self {
            items,
            pages,
            unlinked: rest.unlinked,
            contents: tree.toc == TocPolicy::FromTree,
        }
    }

    /// The nav document and the NCX list this, all of it, in order.
    #[must_use]
    pub fn nav(&self) -> &[NavItem] {
        &self.items
    }

    /// The same entries as the NCX, in `playOrder`; equal to [`Self::nav`] by construction.
    #[must_use]
    pub fn ncx(&self) -> &[NavItem] {
        &self.items
    }

    /// The in-book contents page: the body entries only, nested; empty when the book has no
    /// contents page.
    #[must_use]
    pub fn contents_page(&self) -> Vec<&NavItem> {
        self.items
            .iter()
            .filter(|item| self.contents && item.part == Part::Body)
            .collect()
    }

    /// The pages in reading order: front pages, body, back matter. A page is a front slot or a
    /// node with blocks; empty pages are omitted.
    #[must_use]
    pub fn pages(&self) -> &[SectionId] {
        &self.pages
    }

    /// The 1-based position of `page` in reading order.
    #[must_use]
    pub fn page_number(&self, page: SectionId) -> Option<usize> {
        self.pages
            .iter()
            .position(|candidate| *candidate == page)
            .map(|index| index + 1)
    }

    /// Nodes with no page at or below them, left out of the navigation (recorded, not silent).
    #[must_use]
    pub fn unlinked(&self) -> &[SectionId] {
        &self.unlinked
    }
}

fn number(items: &mut [NavItem]) {
    for (index, item) in items.iter_mut().enumerate() {
        item.play_order = u32::try_from(index + 1).unwrap_or(u32::MAX);
    }
}
