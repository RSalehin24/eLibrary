//! Positional book-information lines (entities README, step 3): lines without labels follow an
//! order, such as title, series, author, translator and editor. A template names the order and
//! carries a prior; the choice must be clear or the caller sends the lines to review.

use domain_text::DisplayText;

use crate::labels::Role;
use crate::people::{Credit, NameLexicons, Person, Verdict, assess};
use crate::split::split_list;

/// What one line of a template holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Title,
    Series,
    /// People, each in all of these roles.
    Credits(Vec<Role>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub id: String,
    pub slots: Vec<Slot>,
    /// Added to the template's fit; a template seen more often in the gold set gets more.
    pub prior: i32,
}

/// A line placed in a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assigned {
    pub slot: Slot,
    pub text: DisplayText,
    /// The people of a `Credits` slot, one per person and role; empty for other slots.
    pub credits: Vec<Credit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    pub template: String,
    pub score: i32,
    /// Score minus the next best template's; `None` when no other template fits the lines.
    pub margin: Option<i32>,
    pub assigned: Vec<Assigned>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Chosen(Matched),
    /// Several templates fit about equally well: a person decides.
    Ambiguous {
        templates: Vec<String>,
    },
    /// No template has this number of lines.
    NoTemplate,
}

const PERSON_FITS: i32 = 2;
const NOT_PERSON_IN_CREDITS: i32 = -4;
const NAME_LIKE_TEXT: i32 = -1;

fn piece_fit(person: &Person) -> i32 {
    match person.verdict {
        Verdict::Person => PERSON_FITS,
        Verdict::Doubtful => 0,
        Verdict::NotPerson => NOT_PERSON_IN_CREDITS,
    }
}

fn people_of(line: &str, lexicons: &NameLexicons) -> Vec<Person> {
    split_list(line)
        .iter()
        .map(|piece| assess(piece, lexicons))
        .collect()
}

fn credits_fit(line: &str, lexicons: &NameLexicons) -> i32 {
    let people = people_of(line, lexicons);
    if people.is_empty() {
        return NOT_PERSON_IN_CREDITS;
    }
    people.iter().map(piece_fit).sum()
}

fn text_fit(line: &str, lexicons: &NameLexicons) -> i32 {
    match assess(line, lexicons).verdict {
        Verdict::Person => NAME_LIKE_TEXT,
        Verdict::Doubtful | Verdict::NotPerson => 0,
    }
}

fn slot_fit(slot: &Slot, line: &str, lexicons: &NameLexicons) -> i32 {
    match slot {
        Slot::Credits(_) => credits_fit(line, lexicons),
        Slot::Title | Slot::Series => text_fit(line, lexicons),
    }
}

fn assign(slot: &Slot, line: &str, lexicons: &NameLexicons) -> Assigned {
    let credits = match slot {
        Slot::Credits(roles) => roles
            .iter()
            .flat_map(|role| {
                people_of(line, lexicons).into_iter().map(|person| Credit {
                    role: *role,
                    person,
                })
            })
            .collect(),
        Slot::Title | Slot::Series => Vec::new(),
    };
    Assigned {
        slot: slot.clone(),
        text: DisplayText::new(line),
        credits,
    }
}

fn fit(template: &Template, lines: &[&str], lexicons: &NameLexicons) -> i32 {
    let fits: i32 = template
        .slots
        .iter()
        .zip(lines)
        .map(|(slot, line)| slot_fit(slot, line, lexicons))
        .sum();
    template.prior + fits
}

/// The ids of the templates within `margin` of the best score, in score order.
fn close_ids(scored: &[(i32, &Template)], best: i32, margin: i32) -> Vec<String> {
    scored
        .iter()
        .filter(|(score, _)| best - score < margin)
        .map(|(_, t)| t.id.clone())
        .collect()
}

/// The templates, the name lexicons and how clear a choice must be.
#[derive(Debug, Clone, Copy)]
pub struct TemplateSet<'a> {
    pub templates: &'a [Template],
    pub lexicons: &'a NameLexicons,
    /// The lead the best template needs over the next one.
    pub min_margin: i32,
}

impl TemplateSet<'_> {
    fn scored(&self, lines: &[&str]) -> Vec<(i32, &Template)> {
        let blank = lines.iter().any(|line| line.trim().is_empty());
        let mut scored: Vec<(i32, &Template)> = self
            .templates
            .iter()
            .filter(|t| !blank && t.slots.len() == lines.len())
            .map(|t| (fit(t, lines, self.lexicons), t))
            .collect();
        scored.sort_by(|(a, ta), (b, tb)| b.cmp(a).then_with(|| ta.id.cmp(&tb.id)));
        scored
    }

    /// Places `lines` (no labelled line among them, none empty) into the template that fits
    /// best. Only templates with exactly as many slots as lines compete. The best is chosen
    /// when it leads the next one by at least `min_margin`; otherwise every template within
    /// that margin of the best is reported as ambiguous. Ties are never broken by order.
    #[must_use]
    pub fn choose(&self, lines: &[&str]) -> Choice {
        let scored = self.scored(lines);
        let run = Run { set: self, lines };
        match scored.as_slice() {
            [] => Choice::NoTemplate,
            [lead] => run.chosen(*lead, None),
            [lead, next, ..] => run.contested(&scored, lead.0 - next.0),
        }
    }
}

/// One call of `choose`: the set and the lines placed.
struct Run<'a, 'b> {
    set: &'a TemplateSet<'a>,
    lines: &'a [&'b str],
}

impl Run<'_, '_> {
    fn contested(&self, scored: &[(i32, &Template)], margin: i32) -> Choice {
        match scored.first() {
            Some(&lead) if margin >= self.set.min_margin => self.chosen(lead, Some(margin)),
            Some(&(best, _)) => Choice::Ambiguous {
                templates: close_ids(scored, best, self.set.min_margin),
            },
            None => Choice::NoTemplate,
        }
    }

    fn chosen(&self, lead: (i32, &Template), margin: Option<i32>) -> Choice {
        let (score, template) = lead;
        let pairs = template.slots.iter().zip(self.lines);
        Choice::Chosen(Matched {
            template: template.id.clone(),
            score,
            margin,
            assigned: pairs
                .map(|(slot, line)| assign(slot, line, self.set.lexicons))
                .collect(),
        })
    }
}
