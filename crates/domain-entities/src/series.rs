//! Series and volume (entities README, section 1): `নাম খণ্ড ১` is the series `নাম`, volume 1.
//! The volume number is part of what the series is (domain model section 9, rule 3): volume 1
//! never equals volume 10, so it is read as a number and never dropped.

use domain_ruleset::Lexicon;
use domain_text::{DisplayText, ExactKey};

/// The most volumes a number is read for; larger numbers are more likely years or prices.
const MAX_VOLUME: u32 = 999;
/// Characters that may hang on the end of a series name once the volume is cut off.
const TRAILING: [char; 8] = [',', '-', '–', '—', ':', '(', '[', '/'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    pub name: DisplayText,
    pub volume: Option<u32>,
}

fn volume_number(token: &str) -> Option<u32> {
    let key = ExactKey::new(token);
    let digits = !key.as_str().is_empty() && key.as_str().bytes().all(|b| b.is_ascii_digit());
    let number: u32 = digits.then(|| key.as_str().parse().ok()).flatten()?;
    (1..=MAX_VOLUME).contains(&number).then_some(number)
}

/// The volume at the end of `tokens`: a volume word followed by a number. Returns the number
/// of tokens it takes and the number.
fn trailing_volume(tokens: &[&str], words: &Lexicon) -> Option<(usize, u32)> {
    let [.., word, number] = tokens else {
        return None;
    };
    let named = words.is_exactly(word);
    named
        .then(|| volume_number(number))
        .flatten()
        .map(|n| (2, n))
}

/// Reads a series line. The volume is the last two words when they are a volume word and a
/// number (`খণ্ড ১`, also in brackets); everything before it, without hanging separators, is
/// the name. `None` when no name is left.
#[must_use]
pub fn parse_series(text: &str, volume_words: &Lexicon) -> Option<Series> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let (taken, volume) =
        trailing_volume(&tokens, volume_words).map_or((0, None), |(n, v)| (n, Some(v)));
    let name = tokens
        .iter()
        .take(tokens.len().saturating_sub(taken))
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let name = name.trim_end_matches(|c: char| TRAILING.contains(&c) || c.is_whitespace());
    (!name.is_empty()).then(|| Series {
        name: DisplayText::new(name),
        volume,
    })
}
