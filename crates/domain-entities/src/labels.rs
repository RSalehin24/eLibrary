//! Label detection (entities README, step 2): a line `label SEP value` names one or more fields;
//! the label is one or several lexicon entries joined by connectors (`অনুবাদ ও সম্পাদনা`).

use domain_ruleset::Lexicon;
use domain_text::DisplayText;

use crate::split::split_list;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Writer,
    Translator,
    Editor,
    Compiler,
    Adaptation,
}

/// What a label can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Role(Role),
    Publisher,
    Edition,
    FirstPublished,
    Original,
}

/// The label lexicons, one per field; an entry matches the whole of one label piece.
#[derive(Debug, Clone)]
pub struct Labels {
    entries: Vec<(Field, Lexicon)>,
}

/// A line whose label named at least one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoLine {
    /// The fields in label order, each once.
    pub fields: Vec<Field>,
    pub value: DisplayText,
}

const KEY_SEPARATORS: [char; 4] = [':', 'ঃ', '–', '—'];

impl Labels {
    #[must_use]
    pub fn new(entries: Vec<(Field, Lexicon)>) -> Self {
        Self { entries }
    }

    fn field_of(&self, piece: &str) -> Option<Field> {
        let hit = |(_, lexicon): &&(Field, Lexicon)| lexicon.is_exactly(piece);
        self.entries.iter().find(hit).map(|(field, _)| *field)
    }

    /// The fields a label names, each once in label order; `None` unless every piece of it is
    /// a known label.
    fn fields_of(&self, label: &str) -> Option<Vec<Field>> {
        let found: Option<Vec<Field>> = split_list(label)
            .iter()
            .map(|piece| self.field_of(piece))
            .collect();
        let mut fields: Vec<Field> = Vec::new();
        found?.into_iter().for_each(|f| push_new(&mut fields, f));
        (!fields.is_empty()).then_some(fields)
    }
}

fn push_new(fields: &mut Vec<Field>, field: Field) {
    if !fields.contains(&field) {
        fields.push(field);
    }
}

/// Reads `text` as `label SEP value`. `None` when there is no separator, no value, or the
/// label is not made only of known labels.
#[must_use]
pub fn parse_info_line(text: &str, labels: &Labels) -> Option<InfoLine> {
    let (label, value) = text.split_once(KEY_SEPARATORS)?;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    Some(InfoLine {
        fields: labels.fields_of(label)?,
        value: DisplayText::new(value),
    })
}
