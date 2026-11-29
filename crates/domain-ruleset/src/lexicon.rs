use std::collections::BTreeSet;

use domain_text::{DisplayText, ExactKey};

const JOINERS: [char; 2] = ['\u{200C}', '\u{200D}'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexiconIssueKind {
    /// The line is not in Unicode normalization form C.
    NotNfc,
    /// The line holds a zero-width joiner or non-joiner.
    HasJoiner,
    /// The entry equals an earlier one after `exact_key`.
    Duplicate,
    /// The line has no letters or digits after `exact_key`.
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexiconIssue {
    /// 1-based line number.
    pub line: usize,
    pub kind: LexiconIssueKind,
}

/// A named list of whole tokens or phrases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lexicon {
    name: String,
    /// Each entry as its tokens after `exact_key`, in file order.
    entries: Vec<Vec<String>>,
}

fn tokens(text: &str) -> Vec<String> {
    ExactKey::new(text)
        .as_str()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn issue_of(line: &str, seen: &BTreeSet<Vec<String>>) -> Option<LexiconIssueKind> {
    let parts = tokens(line);
    if line.chars().any(|c| JOINERS.contains(&c)) {
        Some(LexiconIssueKind::HasJoiner)
    } else if DisplayText::new(line).as_str() != line {
        Some(LexiconIssueKind::NotNfc)
    } else if parts.is_empty() {
        Some(LexiconIssueKind::Empty)
    } else if seen.contains(&parts) {
        Some(LexiconIssueKind::Duplicate)
    } else {
        None
    }
}

fn is_entry_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && !trimmed.starts_with('#')
}

/// Reads every entry line; the entries that are fine and the issues of those that are not.
fn collect(text: &str) -> (Vec<Vec<String>>, Vec<LexiconIssue>) {
    let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut entries = Vec::new();
    let mut issues = Vec::new();
    for (at, line) in text.lines().enumerate().filter(|(_, l)| is_entry_line(l)) {
        let line = line.trim();
        let kind = issue_of(line, &seen);
        issues.extend(kind.map(|kind| LexiconIssue { line: at + 1, kind }));
        let parts = tokens(line);
        let fresh = kind.is_none() && seen.insert(parts.clone());
        entries.extend(fresh.then_some(parts));
    }
    (entries, issues)
}

fn contains_run(parts: &[String], entry: &[String]) -> bool {
    parts.windows(entry.len()).any(|window| window == entry)
}

impl Lexicon {
    /// Parses a lexicon file: blank lines and lines starting with `#` are skipped.
    ///
    /// # Errors
    /// Every line that breaks a rule, with its number.
    pub fn parse(name: &str, text: &str) -> Result<Self, Vec<LexiconIssue>> {
        let (entries, issues) = collect(text);
        let lexicon = Self {
            name: name.to_owned(),
            entries,
        };
        issues.is_empty().then_some(lexicon).ok_or(issues)
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the whole text is one entry.
    #[must_use]
    pub fn is_exactly(&self, text: &str) -> bool {
        let parts = tokens(text);
        self.entries.contains(&parts)
    }

    /// Whether any entry occurs in the text as consecutive whole tokens.
    #[must_use]
    pub fn occurs_in(&self, text: &str) -> bool {
        let parts = tokens(text);
        self.entries.iter().any(|entry| contains_run(&parts, entry))
    }
}
