//! A source with no contents list (Type B): the landing page is the whole book. Its blocks are
//! cut into front matter, body and back matter before the body is inferred.
//!
//! The cut is mine and not checked against a real page (open item): the body starts at the
//! first block that scores as a boundary and is not front furniture (an echo of the title or
//! author, a front heading name, a dedication marker); the back matter starts at the first
//! heading-like block after that whose whole text names an end section.

use domain_classify::{BackLexicons, Hints, Lexicons, is_heading_like};
use domain_document::Block;
use domain_structure::{BoundaryRules, score_blocks};
use domain_text::ExactKey;

/// The three regions of a single page, in page order; together they hold every block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Regions {
    pub front: Vec<Block>,
    pub body: Vec<Block>,
    pub back: Vec<Block>,
}

fn echoes(text: &str, hint: Option<&domain_text::DisplayText>) -> bool {
    hint.is_some_and(|h| ExactKey::new(text) == ExactKey::new(h.as_str()))
}

/// A title that belongs to the front matter, so it cannot open the body.
fn is_front_furniture(title: &str, front: &Lexicons, hints: &Hints) -> bool {
    echoes(title, hints.title.as_ref())
        || echoes(title, hints.author.as_ref())
        || front.front_headings.is_exactly(title)
        || front.dedication_markers.is_exactly(title)
}

fn body_start(
    blocks: &[Block],
    (front, hints): (&Lexicons, &Hints),
    rules: &BoundaryRules,
) -> usize {
    score_blocks(blocks, rules)
        .iter()
        .filter(|s| s.score >= rules.threshold)
        .find(|s| !is_front_furniture(&s.title, front, hints))
        .map_or(0, |s| s.index)
}

fn back_start(blocks: &[Block], from: usize, back: &BackLexicons) -> usize {
    blocks
        .iter()
        .enumerate()
        .skip(from + 1)
        .find(|(_, b)| is_heading_like(b) && back.back_headings.is_exactly(b.text.as_str()))
        .map_or(blocks.len(), |(i, _)| i)
}

/// Cuts the page's blocks. With no boundary at all the front is empty and the whole page is the
/// body (a title echo then stays in the text, which the review shows).
#[must_use]
pub fn split_single(
    blocks: &[Block],
    (front, back): (&Lexicons, &BackLexicons),
    (hints, rules): (&Hints, &BoundaryRules),
) -> Regions {
    let start = body_start(blocks, (front, hints), rules);
    let end = back_start(blocks, start, back);
    let take = |range: std::ops::Range<usize>| blocks.get(range).unwrap_or_default().to_vec();
    Regions {
        front: take(0..start),
        body: take(start..end),
        back: take(end..blocks.len()),
    }
}
