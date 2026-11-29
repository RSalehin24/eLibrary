//! Entities from the book-information page (entities README, steps 1 to 4): every block of the
//! `BookInfo` slot that reads `label: value` gives credits, a publisher, an edition, a first
//! publication date or the original title, each with the block it came from. Lines without a
//! known label are listed, not guessed at (positional templates need their files).

use domain_document::{BlockId, Confidence, FrontKind};
use domain_entities::{
    Credit, Field, Found, InfoLine, Labels, Months, NameLexicons, Ordinals, Org, OrgLexicons,
    OrgVerdict, PartialDate, Source, assess_org, edition_number, found, found_credits, parse_date,
    parse_info_line,
};
use domain_text::DisplayText;

use crate::Composed;

/// The lexicons the recognizers read.
#[derive(Debug, Clone)]
pub struct EntityRules {
    pub labels: Labels,
    pub names: NameLexicons,
    pub orgs: OrgLexicons,
    pub months: Months,
    pub ordinals: Ordinals,
}

/// An edition as the page states it: the text stays the label, the number is read when there
/// is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    pub label: DisplayText,
    pub number: Option<u32>,
}

/// What the book-information page says about the book.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BookFacts {
    pub credits: Vec<Found<Credit>>,
    pub publishers: Vec<Found<Org>>,
    pub editions: Vec<Found<Edition>>,
    pub first_published: Vec<Found<PartialDate>>,
    pub original_titles: Vec<Found<DisplayText>>,
    /// Book-information lines with no known label, in page order.
    pub unlabelled: Vec<BlockId>,
}

fn sure(value: f64) -> Confidence {
    Confidence::new(value).unwrap_or(Confidence::NONE)
}

/// One recognized value of a labelled line.
enum Item {
    Publisher(Found<Org>),
    Edition(Found<Edition>),
    Date(Found<PartialDate>),
    Original(Found<DisplayText>),
}

fn publisher(value: &str, rules: &EntityRules, source: Source<'_>) -> Option<Item> {
    let org = assess_org(value, &rules.orgs)?;
    let confidence = match org.verdict {
        OrgVerdict::Publisher => sure(1.0),
        OrgVerdict::Doubtful => sure(0.5),
    };
    Some(Item::Publisher(found(org, source, confidence)))
}

fn item_of(
    field: Field,
    (line, blocks): (&InfoLine, &[BlockId]),
    rules: &EntityRules,
) -> Option<Item> {
    let source = |rule_id| Source { blocks, rule_id };
    let value = line.value.as_str();
    match field {
        Field::Role(_) => None,
        Field::Publisher => publisher(value, rules, source("info.publisher")),
        Field::Edition => {
            let edition = Edition {
                label: line.value.clone(),
                number: edition_number(value, &rules.ordinals),
            };
            Some(Item::Edition(found(
                edition,
                source("info.edition"),
                sure(1.0),
            )))
        }
        Field::FirstPublished => {
            let date = parse_date(value, &rules.months)?;
            Some(Item::Date(found(
                date,
                source("info.first_published"),
                sure(1.0),
            )))
        }
        Field::Original => Some(Item::Original(found(
            line.value.clone(),
            source("info.original_title"),
            sure(1.0),
        ))),
    }
}

fn keep(facts: &mut BookFacts, item: Item) {
    match item {
        Item::Publisher(f) => facts.publishers.push(f),
        Item::Edition(f) => facts.editions.push(f),
        Item::Date(f) => facts.first_published.push(f),
        Item::Original(f) => facts.original_titles.push(f),
    }
}

/// The facts of one line, added to `facts`.
fn add_line(facts: &mut BookFacts, (id, text): (BlockId, &str), rules: &EntityRules) {
    let Some(line) = parse_info_line(text, &rules.labels) else {
        facts.unlabelled.push(id);
        return;
    };
    let blocks = [id];
    let fields = line.fields.iter();
    let items = fields.filter_map(|field| item_of(*field, (&line, &blocks), rules));
    for item in items.collect::<Vec<Item>>() {
        keep(facts, item);
    }
    let credits = domain_entities::credits(&line, &rules.names);
    let source = Source {
        blocks: &blocks,
        rule_id: "info.credit",
    };
    facts.credits.extend(found_credits(credits, source));
}

/// Reads the facts of the book-information slots of a composed book.
#[must_use]
pub fn facts_of(composed: &Composed, rules: &EntityRules) -> BookFacts {
    let mut facts = BookFacts::default();
    let slots = composed
        .tree
        .front
        .iter()
        .filter(|slot| slot.kind == FrontKind::BookInfo);
    let lines = slots
        .flat_map(|slot| slot.blocks.iter())
        .filter_map(|id| composed.blocks.get(id).map(|b| (*id, b.text.as_str())));
    for line in lines {
        add_line(&mut facts, line, rules);
    }
    facts
}
