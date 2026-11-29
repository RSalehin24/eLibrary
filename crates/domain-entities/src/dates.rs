//! Dates (entities README, step 7): a year, optionally with a month name. Anything else, or a
//! year that could be a Bengali-calendar year, stays text.

use domain_ruleset::Lexicon;
use domain_text::ExactKey;

/// The month names, one lexicon (with its spelling variants) per month number 1 to 12.
#[derive(Debug, Clone)]
pub struct Months {
    months: Vec<(u8, Lexicon)>,
}

impl Months {
    #[must_use]
    pub fn new(months: Vec<(u8, Lexicon)>) -> Self {
        Self { months }
    }

    fn number_of(&self, token: &str) -> Option<u8> {
        let named = |(_, lexicon): &&(u8, Lexicon)| lexicon.is_exactly(token);
        self.months.iter().find(named).map(|(number, _)| *number)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartialDate {
    pub year: u16,
    pub month: Option<u8>,
}

/// The years read as Gregorian; lower ones may be Bengali-calendar years (১৪২৫) and stay text.
const YEARS: std::ops::RangeInclusive<u16> = 1800..=2100;

fn year_of(token: &str) -> Option<u16> {
    let digits = token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit());
    let year: u16 = digits.then(|| token.parse().ok()).flatten()?;
    YEARS.contains(&year).then_some(year)
}

/// `month year` or `year`, in Bengali or ASCII digits. `None` for anything else.
#[must_use]
pub fn parse_date(text: &str, months: &Months) -> Option<PartialDate> {
    let key = ExactKey::new(text);
    let tokens: Vec<&str> = key.as_str().split(' ').collect();
    match tokens.as_slice() {
        [year] => Some(PartialDate {
            year: year_of(year)?,
            month: None,
        }),
        [month, year] => Some(PartialDate {
            year: year_of(year)?,
            month: Some(months.number_of(month)?),
        }),
        _ => None,
    }
}
