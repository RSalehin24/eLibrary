//! The closed label set of the classification stage (classification README, "Labels") and the
//! grammar of a front region over it.

use crate::viterbi::Grammar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Label {
    Title,
    Subtitle,
    AuthorLine,
    BookInfoKV,
    BookInfoLine,
    Dedication,
    FrontHeading,
    FrontProse,
    Epigraph,
    Preface,
    Separator,
    InlineToc,
    Chrome,
    Body,
    Unclassified,
}

/// Every label in index order.
pub const LABELS: [Label; 15] = [
    Label::Title,
    Label::Subtitle,
    Label::AuthorLine,
    Label::BookInfoKV,
    Label::BookInfoLine,
    Label::Dedication,
    Label::FrontHeading,
    Label::FrontProse,
    Label::Epigraph,
    Label::Preface,
    Label::Separator,
    Label::InlineToc,
    Label::Chrome,
    Label::Body,
    Label::Unclassified,
];

impl Label {
    #[must_use]
    pub fn index(self) -> usize {
        LABELS.iter().position(|l| *l == self).unwrap_or(0)
    }

    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        LABELS.get(index).copied()
    }
}

/// The grammar of a front region (informally `Title? Subtitle? AuthorLine* (...)* Body`): a
/// title only first, a subtitle only after a title, an author line only in the title group,
/// anything else in the middle, and `Body` absorbing and the only way to end. `Unclassified`
/// is never chosen by the decoder; it is what a caller reports for a block it could not label.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrontGrammar;

fn in_title_group(label: Label) -> bool {
    matches!(label, Label::Title | Label::Subtitle | Label::AuthorLine)
}

impl Grammar for FrontGrammar {
    fn labels(&self) -> usize {
        LABELS.len()
    }

    fn start(&self, label: usize) -> Option<i64> {
        let label = Label::from_index(label)?;
        (label != Label::Unclassified).then_some(0)
    }

    fn step(&self, from: usize, to: usize) -> Option<i64> {
        let (from, to) = (Label::from_index(from)?, Label::from_index(to)?);
        let legal = match (from, to) {
            (_, Label::Unclassified | Label::Title) => false,
            (Label::Body, next) => next == Label::Body,
            (_, Label::Subtitle) => from == Label::Title,
            (_, Label::AuthorLine) => in_title_group(from),
            _ => true,
        };
        legal.then_some(0)
    }

    fn end(&self, label: usize) -> Option<i64> {
        (Label::from_index(label)? == Label::Body).then_some(0)
    }
}
