//! Type B: a single page without a usable contents list (structure README, REQ-ING-017,
//! INV-ING-017). Boundaries are inferred from scored signals; every inferred node carries its
//! evidence, and an inconsistent candidate set is returned as an ambiguity for review, never
//! turned into a tree.

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_document::{
    Block, BlockKind, Confidence, Evidence, MAX_NODES, Node, SectionKind, SectionTree, SourceRef,
    TocPolicy,
};
use domain_text::DisplayText;

use crate::boundary::{BoundaryRules, Scored, score_blocks};
use crate::section_id;
use crate::type_a::{disambiguate_titles, nest};

/// Parameters of the inference (from the ruleset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeBRules {
    pub boundary: BoundaryRules,
    /// A segment more than this many times the median length, or less than 1/this of it, makes
    /// the candidate set inconsistent. Needs at least three segments.
    pub max_length_ratio: usize,
}

impl Default for TypeBRules {
    fn default() -> Self {
        Self {
            boundary: BoundaryRules::default(),
            max_length_ratio: 20,
        }
    }
}

/// The single page to read: its book, its title and its body blocks (front and back matter
/// already taken out by classification).
#[derive(Debug, Clone, Copy)]
pub struct TypeBInput<'a> {
    pub book: BookId,
    pub title: &'a DisplayText,
    pub blocks: &'a [Block],
}

/// Why a candidate set cannot be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Chapter numbers at one level do not rise; the block is the first out of order.
    MarkerOrder {
        index: usize,
    },
    SegmentTooLong {
        index: usize,
    },
    SegmentTooShort {
        index: usize,
    },
    TooManyBoundaries(usize),
}

/// What review is shown: the accepted candidates with their evidence, and the problems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ambiguity {
    pub accepted: Vec<Scored>,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeB {
    Tree(SectionTree),
    Ambiguous(Ambiguity),
}

fn confidence(score: i32) -> Confidence {
    Confidence::new((f64::from(score) / 8.0).clamp(0.0, 1.0)).unwrap_or(Confidence::NONE)
}

fn heading_level(block: &Block) -> Option<u8> {
    match block.kind {
        BlockKind::Heading { level } => Some(level.get()),
        BlockKind::Paragraph
        | BlockKind::ListItem { .. }
        | BlockKind::Quote
        | BlockKind::Image
        | BlockKind::Separator
        | BlockKind::TableRow
        | BlockKind::Verse => None,
    }
}

/// The depth of each accepted boundary: headings by level relative to the shallowest accepted
/// heading, other boundaries one level below the deepest heading (or 0 when there is none),
/// never more than one below the previous boundary.
fn depths(blocks: &[Block], accepted: &[&Scored]) -> Vec<usize> {
    let levels: Vec<Option<u8>> = accepted
        .iter()
        .map(|s| blocks.get(s.index).and_then(heading_level))
        .collect();
    let shallowest = levels.iter().flatten().min().copied();
    let deepest = levels
        .iter()
        .flatten()
        .max()
        .zip(shallowest)
        .map(|(max, min)| usize::from(max - min));
    let mut previous: Option<usize> = None;
    levels
        .iter()
        .map(|level| {
            let wanted = match (level, shallowest, deepest) {
                (Some(l), Some(min), _) => usize::from(l - min),
                (None, _, Some(deep)) => deep + 1,
                _ => 0,
            };
            let depth = previous.map_or(0, |last| wanted.min(last + 1));
            previous = Some(depth);
            depth
        })
        .collect()
}

fn text_len(blocks: &[Block]) -> usize {
    blocks.iter().map(|b| b.text.as_str().chars().count()).sum()
}

fn marker_problems(accepted: &[&Scored], depths: &[usize]) -> Vec<Problem> {
    let mut last: BTreeMap<usize, u32> = BTreeMap::new();
    accepted
        .iter()
        .zip(depths)
        .filter_map(|(scored, depth)| {
            let number = scored.marker?;
            let before = last.insert(*depth, number);
            before
                .filter(|before| number <= *before)
                .map(|_| Problem::MarkerOrder {
                    index: scored.index,
                })
        })
        .collect()
}

fn length_problem(index: usize, len: usize, (median, ratio): (usize, usize)) -> Option<Problem> {
    let too_long = len > median.saturating_mul(ratio);
    let too_short = len.saturating_mul(ratio) < median;
    match (too_long, too_short) {
        (true, _) => Some(Problem::SegmentTooLong { index }),
        (_, true) => Some(Problem::SegmentTooShort { index }),
        _ => None,
    }
}

fn length_problems(spans: &[(usize, usize)], ratio: usize) -> Vec<Problem> {
    if spans.len() < 3 {
        return Vec::new();
    }
    let mut sorted: Vec<usize> = spans.iter().map(|(_, len)| *len).collect();
    sorted.sort_unstable();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
    spans
        .iter()
        .filter_map(|(index, len)| length_problem(*index, *len, (median, ratio)))
        .collect()
}

fn node_for(book: BookId, (block, own): (&Block, &[Block]), title: &str) -> Node {
    let hash = block.id.to_string();
    Node {
        id: section_id(book, &format!("inferred:{hash}")),
        title: DisplayText::new(title),
        kind: SectionKind::Chapter,
        children: Vec::new(),
        own_blocks: own.iter().map(|b| b.id).collect(),
        source: SourceRef::Inferred {
            boundary_hash: hash,
        },
        evidence: Vec::new(),
        empty: None,
    }
}

fn with_evidence(mut node: Node, block: &Block, (rule, score): (String, i32)) -> Node {
    node.evidence.push(Evidence {
        block_ids: vec![block.id],
        extractor: "type_b".to_owned(),
        rule_id: rule,
        confidence: confidence(score),
    });
    node
}

fn rule_of(scored: &Scored) -> String {
    scored
        .signals
        .iter()
        .map(|s| s.rule_id())
        .collect::<Vec<_>>()
        .join("+")
}

/// One node of a book with no boundary at all: the whole page, titled with the book's title.
fn single_flow(book: BookId, title: &DisplayText, blocks: &[Block]) -> Vec<Node> {
    let Some(first) = blocks.first() else {
        return Vec::new();
    };
    let node = node_for(book, (first, blocks), title.as_str());
    vec![with_evidence(
        node,
        first,
        ("type_b.single_flow".to_owned(), 8),
    )]
}

/// Infers the body tree of a single-page book from its blocks.
#[must_use]
pub fn build_type_b(input: &TypeBInput<'_>, rules: &TypeBRules) -> TypeB {
    let (book, title, blocks) = (input.book, input.title, input.blocks);
    let scored = score_blocks(blocks, &rules.boundary);
    let accepted: Vec<&Scored> = scored
        .iter()
        .filter(|s| s.score >= rules.boundary.threshold)
        .collect();
    if accepted.is_empty() {
        return TypeB::Tree(tree(single_flow(book, title, blocks)));
    }
    let depths = depths(blocks, &accepted);
    let spans = spans_of(&accepted, blocks);
    let mut problems = marker_problems(&accepted, &depths);
    problems.extend(length_problems(&spans, rules.max_length_ratio));
    if accepted.len() > MAX_NODES {
        problems.push(Problem::TooManyBoundaries(accepted.len()));
    }
    if !problems.is_empty() {
        let accepted = accepted.into_iter().cloned().collect();
        return TypeB::Ambiguous(Ambiguity { accepted, problems });
    }
    let mut flat: Vec<(usize, Node)> = lead_in(input, &accepted);
    flat.extend(
        accepted
            .iter()
            .zip(&depths)
            .zip(segments(&accepted, blocks.len()))
            .filter_map(|((scored, depth), range)| boundary_node(input, scored, (*depth, range))),
    );
    TypeB::Tree(tree(nest_flat(flat)))
}

/// The text before the first boundary, kept as an opening section titled with the book's title.
fn lead_in(input: &TypeBInput<'_>, accepted: &[&Scored]) -> Vec<(usize, Node)> {
    let first_index = accepted.first().map_or(0, |s| s.index);
    let own = input.blocks.get(..first_index).unwrap_or_default();
    own.first()
        .map(|lead| {
            let node = node_for(input.book, (lead, own), input.title.as_str());
            (
                0,
                with_evidence(node, lead, ("type_b.lead_in".to_owned(), 8)),
            )
        })
        .into_iter()
        .collect()
}

fn boundary_node(
    input: &TypeBInput<'_>,
    scored: &Scored,
    (depth, (start, end)): (usize, (usize, usize)),
) -> Option<(usize, Node)> {
    let blocks = input.blocks;
    let block = blocks.get(scored.index)?;
    let own = blocks.get(start..end).unwrap_or_default();
    let mut node = node_for(input.book, (block, own), &scored.title);
    if depth > 0 {
        node.kind = SectionKind::Section;
    }
    Some((
        depth,
        with_evidence(node, block, (rule_of(scored), scored.score)),
    ))
}

fn tree(body: Vec<Node>) -> SectionTree {
    SectionTree {
        front: Vec::new(),
        toc: TocPolicy::FromTree,
        body,
        back: Vec::new(),
    }
}

fn nest_flat(flat: Vec<(usize, Node)>) -> Vec<Node> {
    let mut body = nest(flat);
    disambiguate_titles(&mut body);
    body
}

/// The block range each accepted boundary owns: from itself to the next boundary.
fn segments(accepted: &[&Scored], total: usize) -> Vec<(usize, usize)> {
    accepted
        .iter()
        .enumerate()
        .map(|(n, s)| {
            (
                s.index,
                accepted.get(n + 1).map_or(total, |next| next.index),
            )
        })
        .collect()
}

/// Each boundary's index and the text length of the blocks it owns.
fn spans_of(accepted: &[&Scored], blocks: &[Block]) -> Vec<(usize, usize)> {
    segments(accepted, blocks.len())
        .into_iter()
        .map(|(start, end)| (start, text_len(blocks.get(start..end).unwrap_or_default())))
        .collect()
}
