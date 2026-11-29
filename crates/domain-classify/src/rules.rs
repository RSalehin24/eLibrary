//! Emission rules for a front region (classification README, "Emission scores"): each rule has a
//! name and a score for one label; the decoder picks the best legal sequence. Lexicons come
//! from the ruleset and match whole tokens only.

use domain_document::{Block, BlockKind, Mark};
use domain_ruleset::Lexicon;
use domain_text::{DisplayText, ExactKey};

use crate::labels::{FrontGrammar, LABELS, Label};
use crate::viterbi::decode;

/// The lexicons the rules read.
#[derive(Debug, Clone)]
pub struct Lexicons {
    /// Whole texts that head a dedication (উৎসর্গ).
    pub dedication_markers: Lexicon,
    /// Role, publisher and edition labels that start a `key: value` line.
    pub info_keys: Lexicon,
    /// Names of front sections (ভূমিকা, মুখবন্ধ).
    pub front_headings: Lexicon,
    /// Phrases of page furniture.
    pub chrome_phrases: Lexicon,
}

/// What the catalog or the source says about the book, to spot echoes.
#[derive(Debug, Clone, Default)]
pub struct Hints {
    pub title: Option<DisplayText>,
    pub author: Option<DisplayText>,
}

/// The label chosen for one block and the rules that support it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub label: Label,
    pub rules: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub decisions: Vec<Decision>,
    pub score: i64,
    /// Margin to the second best labeling (the confidence); `None` when there is no other.
    pub margin: Option<i64>,
}

pub(crate) const SHORT_WORDS: usize = 12;
const BODY_FIRST: i64 = 10;
const NOT_BODY: i64 = -50;
const KEY_SEPARATORS: [char; 4] = [':', 'ঃ', '–', '—'];

pub(crate) type Fired = Vec<(Label, i64, &'static str)>;

#[must_use]
pub fn is_heading_like(block: &Block) -> bool {
    block.marks.has(Mark::StrongOnly) || matches!(block.kind, BlockKind::Heading { .. })
}

fn key_part(text: &str) -> Option<&str> {
    text.split_once(KEY_SEPARATORS).map(|(key, _)| key)
}

pub(crate) fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

fn echoes(text: &str, hint: Option<&DisplayText>) -> bool {
    hint.is_some_and(|h| {
        ExactKey::new(text) == ExactKey::new(h.as_str()) && !text.trim().is_empty()
    })
}

pub(crate) fn rule(
    on: bool,
    (label, score): (Label, i64),
    id: &'static str,
) -> Option<(Label, i64, &'static str)> {
    on.then_some((label, score, id))
}

/// The rules that read a lexicon.
fn lexicon_rules(block: &Block, lexicons: &Lexicons) -> Fired {
    let text = block.text.as_str();
    let heading = is_heading_like(block);
    let key_hit = key_part(text).is_some_and(|k| lexicons.info_keys.is_exactly(k));
    let chrome_hit = word_count(text) <= SHORT_WORDS && lexicons.chrome_phrases.occurs_in(text);
    [
        rule(
            heading && lexicons.dedication_markers.is_exactly(text),
            (Label::Dedication, 5),
            "dedication.marker_heading",
        ),
        rule(key_hit, (Label::BookInfoKV, 4), "kv.role_label"),
        rule(chrome_hit, (Label::Chrome, 5), "chrome.phrase"),
        rule(
            heading && lexicons.front_headings.is_exactly(text),
            (Label::FrontHeading, 4),
            "front.heading_name",
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The rules that compare with what the source says about the book.
fn hint_rules(text: &str, hints: &Hints) -> Fired {
    let title = echoes(text, hints.title.as_ref());
    let author = echoes(text, hints.author.as_ref());
    [
        rule(title, (Label::Title, 4), "title.echo"),
        rule(author, (Label::AuthorLine, 4), "author.echo"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The rules that read the markup of the block.
pub(crate) fn shape_rules(block: &Block) -> Fired {
    [
        rule(
            block.marks.has(Mark::HasLink),
            (Label::InlineToc, 4),
            "toc.list_shape",
        ),
        rule(
            block.kind == BlockKind::Separator,
            (Label::Separator, 5),
            "separator.kind",
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Every rule that fires on `block`.
fn fired(block: &Block, lexicons: &Lexicons, hints: &Hints) -> Fired {
    let mut all = lexicon_rules(block, lexicons);
    all.extend(hint_rules(block.text.as_str(), hints));
    all.extend(shape_rules(block));
    all
}

/// One row of emission scores: the unknown-text baseline for `FrontProse` plus what fired;
/// `Body` cannot occur inside the region.
fn row(fired: &Fired) -> Vec<i64> {
    let mut row = vec![0_i64; LABELS.len()];
    let mut add = |label: Label, score: i64| row.get_mut(label.index()).map(|cell| *cell += score);
    add(Label::FrontProse, 1);
    for (label, score, _) in fired {
        add(*label, *score);
    }
    add(Label::Body, NOT_BODY);
    row
}

/// The row of the first body block that ends the region: only `Body` fits.
fn body_row() -> Vec<i64> {
    let mut row = vec![NOT_BODY; LABELS.len()];
    if let Some(body) = row.get_mut(Label::Body.index()) {
        *body = BODY_FIRST;
    }
    row
}

fn rules_for(fired: &Fired, label: Label) -> Vec<&'static str> {
    fired
        .iter()
        .filter(|(l, ..)| *l == label)
        .map(|(_, _, rule)| *rule)
        .collect()
}

pub(crate) fn decision_of(index: usize, fired: &Fired) -> Option<Decision> {
    let label = Label::from_index(index)?;
    Some(Decision {
        label,
        rules: rules_for(fired, label),
    })
}

/// Labels every block of a front region. The region ends where the body begins, so the decoder
/// is given one more position for it and its label is not reported. `None` for no decoding
/// (cannot happen with this grammar and a non-empty region).
#[must_use]
pub fn classify_front(front: &[Block], lexicons: &Lexicons, hints: &Hints) -> Option<Classified> {
    let all: Vec<Fired> = front.iter().map(|b| fired(b, lexicons, hints)).collect();
    let mut rows: Vec<Vec<i64>> = all.iter().map(row).collect();
    rows.push(body_row());
    let decoded = decode(&FrontGrammar, &rows)?;
    let decisions = decoded
        .path
        .iter()
        .zip(&all)
        .filter_map(|(index, fired)| decision_of(*index, fired))
        .collect();
    Some(Classified {
        decisions,
        score: decoded.score,
        margin: decoded.margin,
    })
}
