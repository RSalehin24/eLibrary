//! Type B boundary signals (structure README, "Type B"): each block of a single page gets a score
//! from named signals, so every boundary that is accepted later carries its evidence.

use domain_document::{Block, BlockKind, Mark};

/// Scoring parameters (from the ruleset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryRules {
    /// A candidate is accepted at this score or more.
    pub threshold: i32,
    /// Most words in a block that still counts as short.
    pub short_words: usize,
    /// How many long prose blocks before a short block make it "first after a long gap".
    pub gap_blocks: usize,
    /// Fewest consecutive linked blocks that look like a contents list.
    pub toc_run: usize,
}

impl Default for BoundaryRules {
    fn default() -> Self {
        Self {
            threshold: 3,
            short_words: 12,
            gap_blocks: 5,
            toc_run: 3,
        }
    }
}

/// One named reason a block may start a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Heading,
    ShortStrong,
    DottedTitle,
    OrdinalMarker,
    NumberAfterSeparator,
    ShortAfterGap,
    InLinkList,
}

impl Signal {
    /// The rule id stored in evidence.
    #[must_use]
    pub fn rule_id(self) -> &'static str {
        match self {
            Self::Heading => "type_b.heading",
            Self::ShortStrong => "type_b.short_strong",
            Self::DottedTitle => "type_b.dotted_title",
            Self::OrdinalMarker => "type_b.ordinal_marker",
            Self::NumberAfterSeparator => "type_b.number_after_separator",
            Self::ShortAfterGap => "type_b.short_after_gap",
            Self::InLinkList => "type_b.in_link_list",
        }
    }

    fn weight(self) -> i32 {
        match self {
            Self::Heading | Self::DottedTitle => 3,
            Self::ShortStrong | Self::OrdinalMarker | Self::NumberAfterSeparator => 2,
            Self::ShortAfterGap => 1,
            Self::InLinkList => -3,
        }
    }
}

/// A block's score and the signals behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scored {
    pub index: usize,
    pub score: i32,
    pub signals: Vec<Signal>,
    /// The chapter number a marker names, when it names one.
    pub marker: Option<u32>,
    /// The title the boundary gives its section.
    pub title: String,
}

const BENGALI_DIGITS: [char; 10] = ['০', '১', '২', '৩', '৪', '৫', '৬', '৭', '৮', '৯'];
const ORDINALS: [&str; 10] = [
    "প্রথম",
    "দ্বিতীয়",
    "তৃতীয়",
    "চতুর্থ",
    "পঞ্চম",
    "ষষ্ঠ",
    "সপ্তম",
    "অষ্টম",
    "নবম",
    "দশম",
];
const CHAPTER_WORDS: [&str; 2] = ["পরিচ্ছেদ", "অধ্যায়"];

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn digit_value(c: char) -> Option<u32> {
    c.to_digit(10).or_else(|| {
        BENGALI_DIGITS
            .iter()
            .position(|d| *d == c)
            .and_then(|p| u32::try_from(p).ok())
    })
}

/// The number at the start of `text` (Bengali or ASCII digits, at most 4) and what follows it.
fn leading_number(text: &str) -> Option<(u32, &str)> {
    let end = text
        .char_indices()
        .find(|(_, c)| digit_value(*c).is_none())
        .map_or(text.len(), |(at, _)| at);
    let digits = text
        .get(..end)
        .filter(|d| !d.is_empty() && d.chars().count() <= 4)?;
    let value = digits
        .chars()
        .filter_map(digit_value)
        .fold(0_u32, |acc, d| acc * 10 + d);
    Some((value, text.get(end..)?))
}

fn ordinal_number(text: &str) -> Option<(u32, &str)> {
    let (at, word) = ORDINALS
        .iter()
        .enumerate()
        .find(|(_, word)| text.starts_with(**word))?;
    let rest = text.get(word.len()..)?.trim_start();
    let after = CHAPTER_WORDS.iter().find_map(|w| rest.strip_prefix(*w))?;
    Some((u32::try_from(at + 1).ok()?, after))
}

fn chapter_word_number(text: &str) -> Option<(u32, &str)> {
    let rest = CHAPTER_WORDS
        .iter()
        .find_map(|w| text.strip_prefix(*w))?
        .trim_start();
    leading_number(rest)
}

/// A numeric or ordinal marker at the start of the block, followed by a short title or the end.
fn marker(text: &str, rules: &BoundaryRules) -> Option<u32> {
    let text = text.trim();
    let (number, rest) = if let Some((n, rest)) = leading_number(text) {
        let rest = rest.strip_prefix(['।', '.', ')'])?;
        (n, rest)
    } else {
        ordinal_number(text).or_else(|| chapter_word_number(text))?
    };
    let rest = rest.trim_start_matches(['।', '.', ')', ':', '-', ' ']);
    (words(rest) <= rules.short_words).then_some(number)
}

/// `. <title> .` exactly: not `..`, `...` or `|`.
fn dotted_title(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix(". ")?.strip_suffix(" .")?.trim();
    (!inner.is_empty() && !inner.starts_with('.') && !inner.ends_with('.')).then_some(inner)
}

fn only_digits(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && text.chars().all(|c| digit_value(c).is_some())
}

fn ends_sentence(block: &Block) -> bool {
    block.marks.has(Mark::EndsWithDanda) || block.text.as_str().trim_end().ends_with('.')
}

fn is_short(block: &Block, rules: &BoundaryRules) -> bool {
    words(block.text.as_str()) <= rules.short_words
}

/// Whether `index` lies in a run of at least `toc_run` consecutive linked blocks.
fn in_link_run(blocks: &[Block], index: usize, rules: &BoundaryRules) -> bool {
    let linked = |at: usize| blocks.get(at).is_some_and(|b| b.marks.has(Mark::HasLink));
    if !linked(index) {
        return false;
    }
    let before = (0..index).rev().take_while(|at| linked(*at)).count();
    let after = (index + 1..blocks.len())
        .take_while(|at| linked(*at))
        .count();
    before + 1 + after >= rules.toc_run
}

fn after_long_gap(blocks: &[Block], index: usize, rules: &BoundaryRules) -> bool {
    index >= rules.gap_blocks
        && blocks
            .get(index - rules.gap_blocks..index)
            .is_some_and(|prior| {
                prior
                    .iter()
                    .all(|b| !is_short(b, rules) && b.kind == BlockKind::Paragraph)
            })
}

fn signals_of(blocks: &[Block], index: usize, rules: &BoundaryRules) -> (Vec<Signal>, Option<u32>) {
    let Some(block) = blocks.get(index) else {
        return (Vec::new(), None);
    };
    let text = block.text.as_str();
    let number = marker(text, rules);
    let previous_is_separator = index
        .checked_sub(1)
        .and_then(|at| blocks.get(at))
        .is_some_and(|b| b.kind == BlockKind::Separator);
    let short_strong =
        block.marks.has(Mark::StrongOnly) && is_short(block, rules) && !ends_sentence(block);
    let mut signals = Vec::new();
    let mut push_if = |on: bool, signal: Signal| on.then(|| signals.push(signal));
    push_if(
        matches!(block.kind, BlockKind::Heading { .. }),
        Signal::Heading,
    );
    push_if(short_strong, Signal::ShortStrong);
    push_if(dotted_title(text).is_some(), Signal::DottedTitle);
    push_if(number.is_some(), Signal::OrdinalMarker);
    push_if(
        previous_is_separator && only_digits(text),
        Signal::NumberAfterSeparator,
    );
    push_if(
        is_short(block, rules) && after_long_gap(blocks, index, rules),
        Signal::ShortAfterGap,
    );
    push_if(in_link_run(blocks, index, rules), Signal::InLinkList);
    (signals, number)
}

fn marker_of_numeric_block(text: &str) -> Option<u32> {
    leading_number(text.trim())
        .filter(|(_, rest)| rest.is_empty())
        .map(|(n, _)| n)
}

fn scored_at(blocks: &[Block], index: usize, rules: &BoundaryRules) -> Option<Scored> {
    let (signals, number) = signals_of(blocks, index, rules);
    let text = blocks.get(index)?.text.as_str();
    let marker = number.or_else(|| numeric_marker(&signals, text));
    let title = dotted_title(text).unwrap_or_else(|| text.trim()).to_owned();
    let score = signals.iter().map(|s| s.weight()).sum();
    (!signals.is_empty()).then_some(Scored {
        index,
        score,
        signals,
        marker,
        title,
    })
}

fn numeric_marker(signals: &[Signal], text: &str) -> Option<u32> {
    signals
        .contains(&Signal::NumberAfterSeparator)
        .then(|| marker_of_numeric_block(text))
        .flatten()
}

/// Scores every block that has at least one signal. Pure and total.
#[must_use]
pub fn score_blocks(blocks: &[Block], rules: &BoundaryRules) -> Vec<Scored> {
    (0..blocks.len())
        .filter_map(|index| scored_at(blocks, index, rules))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_need_a_number_at_the_start_and_a_short_rest() {
        let rules = BoundaryRules::default();
        assert_eq!(marker("১। সূচনা", &rules), Some(1));
        assert_eq!(marker("12. Beginning", &rules), Some(12));
        assert_eq!(marker("অধ্যায় ২", &rules), Some(2));
        assert_eq!(marker("প্রথম পরিচ্ছেদ", &rules), Some(1));
        assert_eq!(marker("তৃতীয় অধ্যায়: ঝড়", &rules), Some(3));
        assert_eq!(marker("১৯৭১ সালে যুদ্ধ হয়েছিল", &rules), None);
        assert_eq!(
            marker(
                "১। এই বাক্যটি অনেক লম্বা এবং এটি একটি শিরোনাম নয় কারণ এতে অনেক শব্দ আছে",
                &rules
            ),
            None
        );
    }

    #[test]
    fn the_dotted_form_is_exact() {
        assert_eq!(dotted_title(". সূচনা ."), Some("সূচনা"));
        assert_eq!(dotted_title(".. সূচনা .."), None);
        assert_eq!(dotted_title("... সূচনা ..."), None);
        assert_eq!(dotted_title("| সূচনা |"), None);
        assert_eq!(dotted_title(". ."), None);
    }
}
