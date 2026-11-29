//! The shape of a book's structure, classified once (structure README, "Shapes"): it tells which
//! strategy applies (Type A with a source contents list, Type B on a single page) and what the
//! contents look like. Pure and total.

use domain_document::{Block, Node, SectionKind, SectionTree};

use crate::boundary::{BoundaryRules, score_blocks};

/// How a book with a contents list nests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nesting {
    /// Lessons only, no topics.
    FlatLessons,
    /// Every lesson has topics.
    LessonTopicNested,
    /// Some lessons have topics, some do not.
    MixedLessonsAndTopics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A source contents list of lessons and topics.
    Toc(Nesting),
    /// The contents list has parts or volumes above the lessons; the nesting is that of the
    /// lessons beneath them.
    Sectioned(Nesting),
    /// No contents list; headings or markers in the content give boundaries.
    SinglePageHeadingSplit,
    /// No contents list and no usable boundary.
    SinglePageFlow,
    /// Nothing readable.
    NoPublicBody,
}

fn nesting_of(nodes: &[&Node]) -> Nesting {
    let with_children = nodes.iter().filter(|n| !n.children.is_empty()).count();
    if with_children == 0 {
        Nesting::FlatLessons
    } else if with_children == nodes.len() {
        Nesting::LessonTopicNested
    } else {
        Nesting::MixedLessonsAndTopics
    }
}

fn is_part(node: &Node) -> bool {
    node.kind == SectionKind::Part
}

/// The lessons of a node: a part's children, or the node itself.
fn lessons_of(node: &Node) -> Vec<&Node> {
    if is_part(node) {
        node.children.iter().collect()
    } else {
        vec![node]
    }
}

fn toc_shape(body: &[Node]) -> Shape {
    if body.iter().any(is_part) {
        let lessons: Vec<&Node> = body.iter().flat_map(lessons_of).collect();
        return Shape::Sectioned(nesting_of(&lessons));
    }
    Shape::Toc(nesting_of(&body.iter().collect::<Vec<_>>()))
}

/// Classifies a book: `toc` is the tree a source contents list produced (empty body when the
/// source has none), `blocks` the content of the page when there is no list.
#[must_use]
pub fn classify_shape(toc: &SectionTree, blocks: &[Block], rules: &BoundaryRules) -> Shape {
    if !toc.body.is_empty() {
        return toc_shape(&toc.body);
    }
    if blocks.is_empty() {
        return Shape::NoPublicBody;
    }
    let has_boundary = score_blocks(blocks, rules)
        .iter()
        .any(|scored| scored.score >= rules.threshold);
    if has_boundary {
        Shape::SinglePageHeadingSplit
    } else {
        Shape::SinglePageFlow
    }
}
