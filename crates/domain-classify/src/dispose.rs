//! The post-decode rules R1 to R8 (classification README): from the labels to what happens to
//! each block. Every block gets exactly one fate, so the ledger can be filled from the result:
//! it goes to Book Info, the Dedication or a named or unnamed section, or it is dropped with a
//! reason from the closed list. Pure; the caller applies the fates to the ledger.
//!
//! R3 (splitting a block at an inline marker) and the R6/R8 wording (the nav label "Others" and
//! the book language) belong to a later slice and to the builder; here a section says only
//! whether it has a heading.

use std::collections::{BTreeMap, BTreeSet};

use domain_document::{Block, BlockId, ReasonCode};
use domain_text::ExactKey;

use crate::labels::Label;
use crate::rules::Decision;

/// The tunable numbers of the rules (my choices; the plan names them N and "length cap").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    /// A dedication run stops before the block that would take it past this many characters.
    pub dedication_cap_chars: usize,
    /// Shorter texts are never compared for duplicates.
    pub duplicate_min_chars: usize,
    /// Prose with fewer words than this adds nothing new (R5).
    pub min_residual_words: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            dedication_cap_chars: 600,
            duplicate_min_chars: 20,
            min_residual_words: 1,
        }
    }
}

/// What the rules know besides the labels.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub params: Params,
    /// A linked table of contents exists, so an inline one is redundant (R7).
    pub linked_toc: bool,
    /// Blocks already placed elsewhere, to compare texts with (R4).
    pub elsewhere: &'a [(BlockId, &'a str)],
}

/// Where a block goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    BookInfo,
    Dedication,
    /// The section with this index in [`Disposed::sections`].
    Section(usize),
    Dropped(ReasonCode),
}

/// A section of front or back matter; its heading block is its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: Option<BlockId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposed {
    /// One entry per input block, in input order.
    pub fates: Vec<(BlockId, Fate)>,
    /// The sections in order; unnamed ones have no heading.
    pub sections: Vec<Section>,
}

/// What a label asks for, before runs and duplicates are considered.
#[derive(Debug, Clone, Copy)]
enum Step {
    Drop(ReasonCode),
    /// Drops the block and ends any running dedication or section.
    EndRun(ReasonCode),
    Info,
    Marker,
    Heading,
    Prose,
}

fn step_of(decision: &Decision, linked_toc: bool) -> Step {
    let echo = !decision.rules.is_empty();
    match decision.label {
        Label::Title | Label::Subtitle | Label::AuthorLine if echo => {
            Step::EndRun(ReasonCode::TitleAuthorEcho)
        }
        Label::Chrome => Step::Drop(ReasonCode::SourceChrome),
        Label::Separator => Step::EndRun(ReasonCode::SeparatorOnly),
        Label::InlineToc if linked_toc => Step::Drop(ReasonCode::InlineTocSuperseded),
        Label::BookInfoKV | Label::BookInfoLine => Step::Info,
        Label::Dedication => Step::Marker,
        Label::FrontHeading | Label::BackHeading => Step::Heading,
        Label::Title
        | Label::Subtitle
        | Label::AuthorLine
        | Label::InlineToc
        | Label::FrontProse
        | Label::Epigraph
        | Label::Preface
        | Label::BackProse
        | Label::Body
        | Label::Unclassified => Step::Prose,
    }
}

/// Where the walk over the blocks stands.
#[derive(Default)]
struct Walk {
    sections: Vec<Section>,
    open_section: Option<usize>,
    dedication_chars: Option<usize>,
}

fn chars(block: &Block) -> usize {
    block.text.as_str().chars().count()
}

impl Walk {
    fn end_runs(&mut self) {
        self.open_section = None;
        self.dedication_chars = None;
    }

    fn section(&mut self, heading: Option<BlockId>) -> usize {
        self.sections.push(Section { heading });
        let index = self.sections.len() - 1;
        self.open_section = Some(index);
        index
    }

    fn current_section(&mut self) -> usize {
        self.open_section.unwrap_or_else(|| self.section(None))
    }
}

fn apply(walk: &mut Walk, (block, step): (&Block, Step), params: &Params) -> Fate {
    match step {
        Step::Drop(reason) => Fate::Dropped(reason),
        Step::EndRun(reason) => {
            walk.end_runs();
            Fate::Dropped(reason)
        }
        Step::Info => {
            walk.end_runs();
            Fate::BookInfo
        }
        Step::Marker => {
            walk.end_runs();
            walk.dedication_chars = Some(0);
            // The marker word is the dedication page's title, which the builder writes itself.
            Fate::Dropped(ReasonCode::PromotedCopy)
        }
        Step::Heading => {
            walk.end_runs();
            Fate::Section(walk.section(Some(block.id)))
        }
        Step::Prose => prose(walk, block, params),
    }
}

/// Prose joins a running dedication while it fits, else the open section (R3, R5, R6).
fn prose(walk: &mut Walk, block: &Block, params: &Params) -> Fate {
    if has_nothing_new(block, params) {
        return Fate::Dropped(ReasonCode::EmptyAfterNormalization);
    }
    match join_dedication(walk, block, params.dedication_cap_chars) {
        Some(fate) => fate,
        None => Fate::Section(walk.current_section()),
    }
}

fn join_dedication(walk: &mut Walk, block: &Block, cap: usize) -> Option<Fate> {
    let total = walk.dedication_chars? + chars(block);
    walk.dedication_chars = (total <= cap).then_some(total);
    walk.dedication_chars.map(|_| Fate::Dedication)
}

/// R5: text with no letters left after normalization, or fewer words than the minimum.
fn has_nothing_new(block: &Block, params: &Params) -> bool {
    let text = block.text.as_str();
    ExactKey::new(text).as_str().is_empty()
        || text.split_whitespace().count() < params.min_residual_words
}

/// How specific a place is: a fact is kept where it is most specific (R4).
fn rank(fate: Fate) -> u8 {
    match fate {
        Fate::BookInfo => 4,
        Fate::Dedication => 3,
        Fate::Section(_) => 2,
        Fate::Dropped(_) => 0,
    }
}

type Signature = String;

fn signature(text: &str, min_chars: usize) -> Option<Signature> {
    let key = ExactKey::new(text);
    (key.as_str().chars().count() >= min_chars).then(|| key.as_str().to_owned())
}

/// A placed block with the signature it is compared by (none for headings, drops and short
/// texts).
struct Entry {
    id: BlockId,
    fate: Fate,
    sig: Option<Signature>,
}

fn entry_of(block: &Block, fate: Fate, (headings, min): (&BTreeSet<BlockId>, usize)) -> Entry {
    let placed = !matches!(fate, Fate::Dropped(_)) && !headings.contains(&block.id);
    Entry {
        id: block.id,
        fate,
        sig: placed
            .then(|| signature(block.text.as_str(), min))
            .flatten(),
    }
}

fn offer(keepers: &mut BTreeMap<Signature, (u8, BlockId)>, entry: &Entry) {
    let Some(sig) = &entry.sig else { return };
    let better = keepers
        .get(sig)
        .is_none_or(|(best, _)| rank(entry.fate) > *best);
    if better {
        keepers.insert(sig.clone(), (rank(entry.fate), entry.id));
    }
}

/// The block that keeps each signature: anything placed elsewhere first, then the most specific
/// place here, the earliest on a tie.
fn keepers(entries: &[Entry], ctx: &Context<'_>) -> BTreeMap<Signature, (u8, BlockId)> {
    let min = ctx.params.duplicate_min_chars;
    // Reversed, so that the earliest of equal signatures is inserted last and wins.
    let mut keepers: BTreeMap<Signature, (u8, BlockId)> = ctx
        .elsewhere
        .iter()
        .rev()
        .filter_map(|(id, text)| Some((signature(text, min)?, (u8::MAX, *id))))
        .collect();
    for entry in entries {
        offer(&mut keepers, entry);
    }
    keepers
}

fn duplicate_of(entry: &Entry, keepers: &BTreeMap<Signature, (u8, BlockId)>) -> Option<Fate> {
    let (_, kept) = keepers.get(entry.sig.as_ref()?)?;
    (*kept != entry.id).then_some(Fate::Dropped(ReasonCode::DuplicateOf(*kept)))
}

/// R4: of blocks with one signature the keeper stays; the others are dropped as duplicates of
/// it. Headings are never compared.
fn drop_duplicates(entries: &[Entry], ctx: &Context<'_>) -> Vec<Fate> {
    let keepers = keepers(entries, ctx);
    let fate_of = |entry: &Entry| duplicate_of(entry, &keepers).unwrap_or(entry.fate);
    entries.iter().map(fate_of).collect()
}

fn section_of(fate: &Fate) -> Option<usize> {
    match fate {
        Fate::Section(i) => Some(*i),
        Fate::BookInfo | Fate::Dedication | Fate::Dropped(_) => None,
    }
}

fn renumbered(fate: Fate, new_index: &[usize]) -> Fate {
    match fate {
        Fate::Section(i) => Fate::Section(new_index.get(i).copied().unwrap_or(0)),
        Fate::BookInfo | Fate::Dedication | Fate::Dropped(_) => fate,
    }
}

/// Removes unnamed sections that lost all their blocks and renumbers the rest.
fn compact(fates: &mut [Fate], sections: Vec<Section>) -> Vec<Section> {
    let mut members: BTreeMap<usize, usize> = BTreeMap::new();
    for index in fates.iter().filter_map(section_of) {
        *members.entry(index).or_default() += 1;
    }
    let keep: Vec<bool> = sections
        .iter()
        .enumerate()
        .map(|(i, s)| s.heading.is_some() || members.contains_key(&i))
        .collect();
    let mut next = 0_usize;
    let new_index: Vec<usize> = keep
        .iter()
        .map(|kept| {
            let at = next;
            next += usize::from(*kept);
            at
        })
        .collect();
    for fate in fates.iter_mut() {
        *fate = renumbered(*fate, &new_index);
    }
    let kept = sections.into_iter().zip(keep);
    kept.filter_map(|(section, keep)| keep.then_some(section))
        .collect()
}

/// Applies R1 to R8 to a classified region. `None` when `decisions` does not match `blocks`.
#[must_use]
pub fn dispose(blocks: &[Block], decisions: &[Decision], ctx: &Context<'_>) -> Option<Disposed> {
    if blocks.len() != decisions.len() {
        return None;
    }
    let mut walk = Walk::default();
    let fates: Vec<Fate> = blocks
        .iter()
        .zip(decisions)
        .map(|(block, decision)| {
            let step = step_of(decision, ctx.linked_toc);
            apply(&mut walk, (block, step), &ctx.params)
        })
        .collect();
    let headings: BTreeSet<BlockId> = walk.sections.iter().filter_map(|s| s.heading).collect();
    let skip = (&headings, ctx.params.duplicate_min_chars);
    let entries: Vec<Entry> = blocks
        .iter()
        .zip(&fates)
        .map(|(block, fate)| entry_of(block, *fate, skip))
        .collect();
    let mut fates = drop_duplicates(&entries, ctx);
    let sections = compact(&mut fates, walk.sections);
    Some(Disposed {
        fates: blocks.iter().map(|b| b.id).zip(fates).collect(),
        sections,
    })
}
