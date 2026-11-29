//! Edition numbers (entities README, section 7): an ordinal word counts only as a whole token,
//! so প্রথমা is never read as প্রথম.

use domain_ruleset::Lexicon;
use domain_text::ExactKey;

/// The ordinal words, one lexicon (with its spellings) per number.
#[derive(Debug, Clone)]
pub struct Ordinals {
    words: Vec<(u32, Lexicon)>,
}

impl Ordinals {
    #[must_use]
    pub fn new(words: Vec<(u32, Lexicon)>) -> Self {
        Self { words }
    }

    fn number_of(&self, token: &str) -> Option<u32> {
        let named = |(_, lexicon): &&(u32, Lexicon)| lexicon.is_exactly(token);
        self.words.iter().find(named).map(|(number, _)| *number)
    }
}

/// The most editions a number is read for; larger numbers are more likely years or prices.
const MAX_EDITION: u32 = 99;

fn digits_of(token: &str) -> Option<u32> {
    let digits = !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit());
    let number: u32 = digits.then(|| token.parse().ok()).flatten()?;
    (1..=MAX_EDITION).contains(&number).then_some(number)
}

/// The edition number a text names: the first ordinal word or plain number of 1 to 99 in it.
/// `None` when it names none (the text stays the edition's label).
#[must_use]
pub fn edition_number(text: &str, ordinals: &Ordinals) -> Option<u32> {
    let key = ExactKey::new(text);
    let found = |token: &str| ordinals.number_of(token).or_else(|| digits_of(token));
    key.as_str().split(' ').find_map(found)
}
