//! The back region (classification README, "Scope"): the blocks after the last body chapter.
//! Same method as the front: rules score each block, the decoder picks the best legal sequence.

use domain_document::Block;
use domain_ruleset::Lexicon;

use crate::labels::{BackGrammar, LABELS, Label};
use crate::rules::{
    Classified, Fired, SHORT_WORDS, decision_of, is_heading_like, rule, word_count,
};
use crate::viterbi::decode;

/// The lexicons the back rules read.
#[derive(Debug, Clone)]
pub struct BackLexicons {
    /// Names of end sections (লেখক পরিচিতি, গ্রন্থপঞ্জি).
    pub back_headings: Lexicon,
    /// Phrases of page furniture.
    pub chrome_phrases: Lexicon,
}

fn back_fired(block: &Block, lexicons: &BackLexicons) -> Fired {
    let text = block.text.as_str();
    let named = is_heading_like(block) && lexicons.back_headings.is_exactly(text);
    let chrome = word_count(text) <= SHORT_WORDS && lexicons.chrome_phrases.occurs_in(text);
    let mut all: Fired = [
        rule(named, (Label::BackHeading, 4), "back.heading_name"),
        rule(chrome, (Label::Chrome, 5), "chrome.phrase"),
    ]
    .into_iter()
    .flatten()
    .collect();
    all.extend(
        crate::rules::shape_rules(block)
            .into_iter()
            .filter(|(l, ..)| *l == Label::Separator),
    );
    all
}

fn back_row(fired: &Fired) -> Vec<i64> {
    let mut row = vec![0_i64; LABELS.len()];
    let mut add = |label: Label, score: i64| row.get_mut(label.index()).map(|cell| *cell += score);
    add(Label::BackProse, 1);
    for (label, score, _) in fired {
        add(*label, *score);
    }
    row
}

/// Labels every block of a back region; an empty region gives an empty result.
#[must_use]
pub fn classify_back(back: &[Block], lexicons: &BackLexicons) -> Option<Classified> {
    if back.is_empty() {
        return Some(Classified {
            decisions: Vec::new(),
            score: 0,
            margin: None,
        });
    }
    let all: Vec<Fired> = back.iter().map(|b| back_fired(b, lexicons)).collect();
    let rows: Vec<Vec<i64>> = all.iter().map(back_row).collect();
    let decoded = decode(&BackGrammar, &rows)?;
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
