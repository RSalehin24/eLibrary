//! The JSON files of a ruleset (rulesets README, "Layout"; D-133): `ruleset.json` (version and
//! thresholds), `labels_<language>.json` (page headings) and `templates/*.json` (positional
//! book-information templates). Strict like the scrape manifest: an unknown key, a wrong type or
//! a value out of bounds is an error naming the file, so a file written for another version
//! never half-loads.

use std::collections::BTreeSet;

use domain_entities::{Role, Slot, Template};
use domain_text::{DisplayText, NORMALIZER_VERSION};
use serde::Deserialize;

/// Largest value of the version text, of a heading and of a template id.
const MAX_TEXT: usize = 100;
const MAX_TEMPLATES_PER_FILE: usize = 200;
const MAX_SLOTS: usize = 8;

/// What is wrong with a file; the loader adds the file's name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileError {
    #[error("not valid JSON for this file: {0}")]
    Json(String),
    #[error("`{0}` is out of bounds")]
    Bound(&'static str),
    #[error("the normalizer version is {found}, this build has {expected}")]
    Normalizer { found: u32, expected: u32 },
    #[error("template id `{0}` is used twice")]
    DuplicateTemplate(String),
}

fn json<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, FileError> {
    serde_json::from_str(text).map_err(|error| FileError::Json(error.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: String,
    normalizer_version: u32,
    thresholds: ThresholdsFile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThresholdsFile {
    min_template_margin: i32,
    min_chapter_chars: usize,
}

/// The thresholds and the identity of a ruleset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub version: String,
    /// The lead the best positional template needs over the next one.
    pub min_template_margin: i32,
    /// The audit's threshold for an empty chapter; 0 turns the check off.
    pub min_chapter_chars: usize,
}

/// Reads `ruleset.json`.
///
/// # Errors
/// [`FileError`] for bad JSON, an unknown key, a value out of bounds or a normalizer version
/// this build does not have (keys would not match).
pub fn parse_settings(text: &str) -> Result<Settings, FileError> {
    let file: SettingsFile = json(text)?;
    if file.normalizer_version != NORMALIZER_VERSION {
        return Err(FileError::Normalizer {
            found: file.normalizer_version,
            expected: NORMALIZER_VERSION,
        });
    }
    let version_ok = (1..=MAX_TEXT).contains(&file.version.len())
        && file
            .version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !version_ok {
        return Err(FileError::Bound("version"));
    }
    if !(0..=100).contains(&file.thresholds.min_template_margin) {
        return Err(FileError::Bound("thresholds.min_template_margin"));
    }
    if file.thresholds.min_chapter_chars > 100_000 {
        return Err(FileError::Bound("thresholds.min_chapter_chars"));
    }
    Ok(Settings {
        version: file.version,
        min_template_margin: file.thresholds.min_template_margin,
        min_chapter_chars: file.thresholds.min_chapter_chars,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelsFile {
    contents: String,
    dedication: String,
    book_info: String,
    others: String,
}

/// The headings of the fixed pages in one language (the builder's `Labels`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLabels {
    pub contents: DisplayText,
    pub dedication: DisplayText,
    pub book_info: DisplayText,
    pub others: DisplayText,
}

fn heading(text: &str, name: &'static str) -> Result<DisplayText, FileError> {
    let shown = DisplayText::new(text.trim());
    let fits = !shown.as_str().is_empty() && shown.as_str().chars().count() <= MAX_TEXT;
    fits.then_some(shown).ok_or(FileError::Bound(name))
}

/// Reads `labels_<language>.json`.
///
/// # Errors
/// [`FileError`] for bad JSON, an unknown key or a heading that is empty or longer than 100
/// characters.
pub fn parse_labels(text: &str) -> Result<PageLabels, FileError> {
    let file: LabelsFile = json(text)?;
    Ok(PageLabels {
        contents: heading(&file.contents, "contents")?,
        dedication: heading(&file.dedication, "dedication")?,
        book_info: heading(&file.book_info, "book_info")?,
        others: heading(&file.others, "others")?,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplatesFile {
    templates: Vec<TemplateEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateEntry {
    id: String,
    prior: i32,
    slots: Vec<SlotEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
enum SlotEntry {
    Title,
    Series,
    Credits { roles: Vec<RoleName> },
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum RoleName {
    Writer,
    Translator,
    Editor,
    Compiler,
    Adaptation,
}

fn role_of(name: RoleName) -> Role {
    match name {
        RoleName::Writer => Role::Writer,
        RoleName::Translator => Role::Translator,
        RoleName::Editor => Role::Editor,
        RoleName::Compiler => Role::Compiler,
        RoleName::Adaptation => Role::Adaptation,
    }
}

fn slot_of(entry: SlotEntry) -> Result<Slot, FileError> {
    match entry {
        SlotEntry::Title => Ok(Slot::Title),
        SlotEntry::Series => Ok(Slot::Series),
        SlotEntry::Credits { roles } => credits_slot(&roles),
    }
}

/// A credits slot: one to five roles, none twice.
fn credits_slot(roles: &[RoleName]) -> Result<Slot, FileError> {
    let distinct: BTreeSet<RoleName> = roles.iter().copied().collect();
    if roles.is_empty() || distinct.len() != roles.len() {
        return Err(FileError::Bound("slots.roles"));
    }
    Ok(Slot::Credits(roles.iter().copied().map(role_of).collect()))
}

fn template_of(entry: TemplateEntry) -> Result<Template, FileError> {
    let id_ok = (1..=MAX_TEXT).contains(&entry.id.len())
        && entry
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if !id_ok {
        return Err(FileError::Bound("templates.id"));
    }
    if !(1..=MAX_SLOTS).contains(&entry.slots.len()) {
        return Err(FileError::Bound("templates.slots"));
    }
    if !(-1000..=1000).contains(&entry.prior) {
        return Err(FileError::Bound("templates.prior"));
    }
    let slots: Result<Vec<Slot>, FileError> = entry.slots.into_iter().map(slot_of).collect();
    Ok(Template {
        id: entry.id,
        slots: slots?,
        prior: entry.prior,
    })
}

/// Reads one `templates/*.json`.
///
/// # Errors
/// [`FileError`] for bad JSON, an unknown key or kind, an id that is not 1 to 100 letters,
/// digits, `-` or `_`, a template with no slot or more than 8, a repeated role in one slot, or
/// two templates of one file with the same id.
pub fn parse_templates(text: &str) -> Result<Vec<Template>, FileError> {
    let file: TemplatesFile = json(text)?;
    if file.templates.len() > MAX_TEMPLATES_PER_FILE {
        return Err(FileError::Bound("templates"));
    }
    let templates: Vec<Template> = file
        .templates
        .into_iter()
        .map(template_of)
        .collect::<Result<_, _>>()?;
    let mut seen = BTreeSet::new();
    match templates.iter().find(|t| !seen.insert(t.id.as_str())) {
        Some(template) => Err(FileError::DuplicateTemplate(template.id.clone())),
        None => Ok(templates),
    }
}
