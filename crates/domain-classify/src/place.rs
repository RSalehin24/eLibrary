//! From fates to the section tree: the front slots (Book Info, Dedication, front sections) and
//! the back nodes, each with a stable id, plus the drops the ledger needs. A heading block
//! becomes its section's title, so it is dropped as `PromotedCopy` (I-40: the plan does not say
//! which reason a promoted heading takes).

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_document::{
    Block, BlockId, Confidence, Evidence, FrontKind, FrontSlot, Node, ReasonCode, SectionKind,
    SourceRef,
};
use domain_structure::section_id;
use domain_text::DisplayText;

use crate::dispose::{Disposed, Fate};

/// What a region contributes besides its slots: the blocks to drop and why.
pub type Drops = Vec<(BlockId, ReasonCode)>;

/// The placed front or back of a book.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed<T> {
    pub items: Vec<T>,
    pub drops: Drops,
}

/// Who owns each block of a section, in input order, and the drops of the whole region.
struct Members {
    of_section: BTreeMap<usize, Vec<BlockId>>,
    book_info: Vec<BlockId>,
    dedication: Vec<BlockId>,
    drops: Drops,
}

fn route(found: &mut Members, (id, fate): (BlockId, Fate), is_heading: bool) {
    match fate {
        Fate::Section(_) if is_heading => found.drops.push((id, ReasonCode::PromotedCopy)),
        Fate::Section(i) => found.of_section.entry(i).or_default().push(id),
        Fate::BookInfo => found.book_info.push(id),
        Fate::Dedication => found.dedication.push(id),
        Fate::Dropped(reason) => found.drops.push((id, reason)),
    }
}

fn members(disposed: &Disposed) -> Members {
    let headings: Vec<BlockId> = disposed.sections.iter().filter_map(|s| s.heading).collect();
    let mut found = Members {
        of_section: BTreeMap::new(),
        book_info: Vec::new(),
        dedication: Vec::new(),
        drops: Vec::new(),
    };
    for (id, fate) in &disposed.fates {
        route(&mut found, (*id, *fate), headings.contains(id));
    }
    found
}

fn title_of(blocks: &[Block], heading: Option<BlockId>) -> Option<DisplayText> {
    let id = heading?;
    blocks.iter().find(|b| b.id == id).map(|b| b.text.clone())
}

fn slot(
    (book, key): (BookId, &str),
    (kind, title): (FrontKind, Option<DisplayText>),
    blocks: Vec<BlockId>,
) -> FrontSlot {
    FrontSlot {
        id: section_id(book, key),
        kind,
        title,
        blocks,
    }
}

fn section_kind(title: Option<&DisplayText>) -> FrontKind {
    title.map_or(FrontKind::Unnamed, |_| FrontKind::Named)
}

fn fixed_slots(book: BookId, found: &Members) -> Vec<FrontSlot> {
    let fixed = [
        ("front:book-info", FrontKind::BookInfo, &found.book_info),
        ("front:dedication", FrontKind::Dedication, &found.dedication),
    ];
    let to_slot = |(key, kind, ids): (&str, FrontKind, &Vec<BlockId>)| {
        slot((book, key), (kind, None), ids.clone())
    };
    fixed.into_iter().map(to_slot).collect()
}

/// The front slots in page order: Book Info, Dedication, then the sections as they came. A
/// page with no block is not emitted. Ids depend on the book and the slot only.
#[must_use]
pub fn place_front(book: BookId, blocks: &[Block], disposed: &Disposed) -> Placed<FrontSlot> {
    let found = members(disposed);
    let sections = disposed
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| {
            let ids = found.of_section.get(&index).cloned().unwrap_or_default();
            let title = title_of(blocks, section.heading);
            let kind = section_kind(title.as_ref());
            slot((book, &format!("front:{index}")), (kind, title), ids)
        });
    let items = fixed_slots(book, &found).into_iter().chain(sections);
    Placed {
        items: items.filter(|s| !s.blocks.is_empty()).collect(),
        drops: found.drops,
    }
}

/// The unnamed-section label for the i-th (0-based) of n; the book's language is the caller's.
pub type OtherLabel<'a> = &'a dyn Fn(usize, usize) -> DisplayText;

fn node(
    (book, index): (BookId, usize),
    (title, ids): (DisplayText, Vec<BlockId>),
    sure: Confidence,
) -> Node {
    let boundary = ids.first().map_or_else(String::new, ToString::to_string);
    Node {
        id: section_id(book, &format!("back:{index}")),
        title,
        kind: SectionKind::Section,
        children: Vec::new(),
        own_blocks: ids.clone(),
        source: SourceRef::Inferred {
            boundary_hash: boundary,
        },
        evidence: vec![Evidence {
            block_ids: ids,
            extractor: "classify".to_owned(),
            rule_id: "back.section".to_owned(),
            confidence: sure,
        }],
        empty: None,
    }
}

/// Titles back sections: a heading's text, else the label of the next unnamed one.
struct Titles<'a> {
    unnamed: OtherLabel<'a>,
    total: usize,
    next: usize,
}

impl Titles<'_> {
    fn title(&mut self, heading: Option<DisplayText>) -> DisplayText {
        let at = self.next;
        self.next += usize::from(heading.is_none());
        heading.unwrap_or_else(|| (self.unnamed)(at, self.total))
    }
}

type Kept = (usize, Option<DisplayText>, Vec<BlockId>);

fn kept_sections(blocks: &[Block], disposed: &Disposed, found: &Members) -> Vec<Kept> {
    let of = |i: usize| found.of_section.get(&i).cloned().unwrap_or_default();
    let all = disposed.sections.iter().enumerate();
    let sections = all.map(|(i, s)| (i, title_of(blocks, s.heading), of(i)));
    sections.filter(|(_, _, ids)| !ids.is_empty()).collect()
}

/// The back sections in order, one node per section that has blocks; unnamed ones are titled by
/// `unnamed(i, n)`. `sure` is the confidence recorded as evidence.
#[must_use]
pub fn place_back(
    book: BookId,
    (blocks, disposed): (&[Block], &Disposed),
    (unnamed, sure): (OtherLabel<'_>, Confidence),
) -> Placed<Node> {
    let found = members(disposed);
    let kept = kept_sections(blocks, disposed, &found);
    let total = kept.iter().filter(|(_, title, _)| title.is_none()).count();
    let mut titles = Titles {
        unnamed,
        total,
        next: 0,
    };
    let items = kept
        .into_iter()
        .map(|(index, heading, ids)| node((book, index), (titles.title(heading), ids), sure))
        .collect();
    Placed {
        items,
        drops: found.drops,
    }
}
