//! Name recognition (entities README, step 5): a candidate is a person when it looks like a
//! name; each observation is a named feature with a score, not a veto, and the verdict comes
//! from the sum.

use domain_ruleset::Lexicon;
use domain_text::DisplayText;

use crate::labels::{Field, InfoLine, Role};
use crate::split::split_list;

/// The lexicons name recognition reads.
#[derive(Debug, Clone)]
pub struct NameLexicons {
    /// Titles before a name (ডক্টর, অধ্যাপক): kept apart, never a reason to reject.
    pub honorifics: Lexicon,
    /// Words that are never part of a person's name (months, cities, topic words, role words).
    pub non_person: Lexicon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Person,
    /// Might be a person; a reviewer should look.
    Doubtful,
    NotPerson,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub honorific: Option<DisplayText>,
    pub name: DisplayText,
    pub verdict: Verdict,
    pub score: i32,
    /// The features that fired, in the order they were checked.
    pub rules: Vec<&'static str>,
}

const MAX_NAME_TOKENS: usize = 4;
const PERSON_AT: i32 = 3;
const SENTENCE_MARKS: [char; 8] = ['।', '!', '?', ';', '"', '(', ')', '…'];

fn letter_like(c: char) -> bool {
    let bengali_letter_or_sign = ('\u{0980}'..='\u{09FF}').contains(&c)
        && !('\u{09E6}'..='\u{09EF}').contains(&c)
        && !('\u{09F2}'..='\u{09FE}').contains(&c);
    c.is_alphabetic() || bengali_letter_or_sign || c == '\u{200C}' || c == '\u{200D}'
}

/// A name token is letters, optionally closed by a full stop (an initial: জে.).
fn is_name_token(token: &str) -> bool {
    let body = token.strip_suffix('.').unwrap_or(token);
    !body.is_empty() && body.chars().all(letter_like)
}

type Feature = (bool, i32, &'static str);

fn features(tokens: &[&str], non_person: bool) -> [Feature; 6] {
    let text = tokens.join(" ");
    [
        (
            (1..=MAX_NAME_TOKENS).contains(&tokens.len()),
            2,
            "name.token_count",
        ),
        (tokens.len() > MAX_NAME_TOKENS, -3, "name.too_many_tokens"),
        (text.chars().any(char::is_numeric), -4, "name.digit"),
        (
            text.chars().any(|c| SENTENCE_MARKS.contains(&c)),
            -4,
            "name.punctuation",
        ),
        (non_person, -6, "name.non_person"),
        (tokens.iter().all(|t| is_name_token(t)), 2, "name.shape"),
    ]
}

fn verdict_of(score: i32) -> Verdict {
    match score {
        s if s >= PERSON_AT => Verdict::Person,
        s if s >= 0 => Verdict::Doubtful,
        _ => Verdict::NotPerson,
    }
}

/// Splits leading honorific tokens from the name tokens.
fn split_honorific<'a>(tokens: &[&'a str], honorifics: &Lexicon) -> (Vec<&'a str>, Vec<&'a str>) {
    let count = tokens
        .iter()
        .take_while(|token| honorifics.is_exactly(token))
        .count();
    let (title, rest) = tokens.split_at(count);
    (title.to_vec(), rest.to_vec())
}

/// Judges one candidate name.
#[must_use]
pub fn assess(candidate: &str, lexicons: &NameLexicons) -> Person {
    let all: Vec<&str> = candidate.split_whitespace().collect();
    let (title, name) = split_honorific(&all, &lexicons.honorifics);
    let non_person = lexicons.non_person.occurs_in(&name.join(" "));
    let mut fired: Vec<Feature> = features(&name, non_person)
        .into_iter()
        .filter(|(on, ..)| *on)
        .collect();
    if !title.is_empty() {
        fired.push((true, 1, "name.honorific"));
    }
    let score: i32 = if name.is_empty() {
        -10
    } else {
        fired.iter().map(|(_, s, _)| *s).sum()
    };
    Person {
        honorific: (!title.is_empty()).then(|| DisplayText::new(&title.join(" "))),
        name: DisplayText::new(&name.join(" ")),
        verdict: verdict_of(score),
        score,
        rules: fired.iter().map(|(_, _, id)| *id).collect(),
    }
}

/// One person in one role, from a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub role: Role,
    pub person: Person,
}

/// The credits of a line: every person of its value, once for each role its label names.
#[must_use]
pub fn credits(line: &InfoLine, lexicons: &NameLexicons) -> Vec<Credit> {
    let roles = line.fields.iter().filter_map(|field| match field {
        Field::Role(role) => Some(*role),
        Field::Publisher | Field::Edition | Field::FirstPublished | Field::Original => None,
    });
    let people: Vec<Person> = split_list(line.value.as_str())
        .iter()
        .map(|candidate| assess(candidate, lexicons))
        .collect();
    roles
        .flat_map(|role| {
            people.iter().map(move |person| Credit {
                role,
                person: person.clone(),
            })
        })
        .collect()
}
