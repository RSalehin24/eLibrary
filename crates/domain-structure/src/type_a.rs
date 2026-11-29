//! Type A: the source's table of contents is authoritative (structure README, rules 1 to 4).
//! Entries arrive merged in source order; chapters are the entries whose path starts with a
//! chapter prefix, cross-references are excluded and recorded, the rest is nested by depth.

use std::collections::{BTreeMap, BTreeSet};

use contracts_ids::BookId;
use domain_document::{MAX_NODES, Node, SectionKind, SectionTree, SourceRef, TocPolicy};
use domain_text::DisplayText;

use crate::section_id;

/// One entry of the unified source contents; `depth` 0 is the top level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub path: String,
    pub title: DisplayText,
    pub depth: u8,
}

/// Which paths are chapters and which are cross-references (from the ruleset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocRules {
    pub chapter_prefixes: Vec<String>,
    pub cross_reference_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcludedReason {
    /// A link to another book.
    CrossReference,
    /// The path matches no chapter prefix.
    NotAChapter,
    /// The same page is listed again; the first entry is kept.
    RepeatedPage,
    /// More entries than a tree may hold; the rest are not read.
    BeyondLimit,
}

/// An entry that is not part of the tree, with why (recorded, never silent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluded {
    pub path: String,
    pub title: DisplayText,
    pub reason: ExcludedReason,
}

/// The body skeleton and what was left out of it.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeA {
    pub tree: SectionTree,
    pub excluded: Vec<Excluded>,
}

fn starts_with_any(path: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|prefix| path.starts_with(prefix.as_str()))
}

fn reason_for(
    entry: &TocEntry,
    rules: &TocRules,
    (kept, seen): (usize, &mut BTreeSet<String>),
) -> Option<ExcludedReason> {
    if kept > MAX_NODES {
        return Some(ExcludedReason::BeyondLimit);
    }
    if starts_with_any(&entry.path, &rules.cross_reference_prefixes) {
        return Some(ExcludedReason::CrossReference);
    }
    if !starts_with_any(&entry.path, &rules.chapter_prefixes) {
        return Some(ExcludedReason::NotAChapter);
    }
    (!seen.insert(entry.path.clone())).then_some(ExcludedReason::RepeatedPage)
}

/// Splits the entries into those that become nodes and those that are recorded as excluded.
fn sift<'a>(entries: &'a [TocEntry], rules: &TocRules) -> (Vec<&'a TocEntry>, Vec<Excluded>) {
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    let mut excluded = Vec::new();
    for entry in entries {
        match reason_for(entry, rules, (kept.len(), &mut seen)) {
            Some(reason) => excluded.push(excluded_entry(entry, reason)),
            None => kept.push(entry),
        }
    }
    (kept, excluded)
}

/// Builds the body skeleton of the book from its table of contents. Leaves have no blocks yet:
/// [`crate::attach`] gives them theirs.
#[must_use]
pub fn build_type_a(book: BookId, entries: &[TocEntry], rules: &TocRules) -> TypeA {
    let (kept, excluded) = sift(entries, rules);
    let flat: Vec<(usize, Node)> = nest_depths(&kept)
        .into_iter()
        .zip(&kept)
        .map(|(depth, entry)| (depth, node_of(book, entry, depth)))
        .collect();
    let mut body = nest(flat);
    disambiguate_titles(&mut body);
    TypeA {
        tree: SectionTree {
            front: Vec::new(),
            toc: TocPolicy::FromTree,
            body,
            back: Vec::new(),
        },
        excluded,
    }
}

fn excluded_entry(entry: &TocEntry, reason: ExcludedReason) -> Excluded {
    Excluded {
        path: entry.path.clone(),
        title: entry.title.clone(),
        reason,
    }
}

/// The depth each kept entry gets: never more than one below the previous entry, never negative.
fn nest_depths(entries: &[&TocEntry]) -> Vec<usize> {
    let mut previous: Option<usize> = None;
    entries
        .iter()
        .map(|entry| {
            let wanted = usize::from(entry.depth);
            let depth = previous.map_or(0, |last| wanted.min(last + 1));
            previous = Some(depth);
            depth
        })
        .collect()
}

fn node_of(book: BookId, entry: &TocEntry, depth: usize) -> Node {
    Node {
        id: section_id(book, &entry.path),
        title: entry.title.clone(),
        kind: if depth == 0 {
            SectionKind::Chapter
        } else {
            SectionKind::Section
        },
        children: Vec::new(),
        own_blocks: Vec::new(),
        source: SourceRef::Toc {
            path: entry.path.clone(),
        },
        evidence: Vec::new(),
        empty: None,
    }
}

/// Nests a depth-annotated sequence: each node becomes a child of the nearest earlier node that
/// is one level up. Iterative, so a long chain cannot overflow the stack.
pub(crate) fn nest(flat: Vec<(usize, Node)>) -> Vec<Node> {
    let mut roots: Vec<Node> = Vec::new();
    let mut open: Vec<(usize, Node)> = Vec::new();
    for (depth, node) in flat {
        close_to(&mut open, &mut roots, depth);
        open.push((depth, node));
    }
    close_to(&mut open, &mut roots, 0);
    roots
}

/// Closes open nodes at `depth` or deeper, attaching each to its parent or to the roots.
fn close_to(open: &mut Vec<(usize, Node)>, roots: &mut Vec<Node>, depth: usize) {
    while open
        .last()
        .is_some_and(|(open_depth, _)| *open_depth >= depth)
    {
        finish_last(open, roots);
    }
}

fn finish_last(open: &mut Vec<(usize, Node)>, roots: &mut Vec<Node>) {
    let Some((_, done)) = open.pop() else {
        return;
    };
    match open.last_mut() {
        Some((_, parent)) => parent.children.push(done),
        None => roots.push(done),
    }
}

const BENGALI_DIGITS: [char; 10] = ['০', '১', '২', '৩', '৪', '৫', '৬', '৭', '৮', '৯'];

fn bengali_number(n: usize) -> String {
    n.to_string()
        .chars()
        .map(|digit| {
            let index = digit.to_digit(10).and_then(|d| usize::try_from(d).ok());
            index
                .and_then(|at| BENGALI_DIGITS.get(at))
                .copied()
                .unwrap_or(digit)
        })
        .collect()
}

/// The title of the `seen`th sibling with this title: the first is unchanged.
fn titled(title: &DisplayText, seen: usize) -> DisplayText {
    if seen <= 1 {
        return title.clone();
    }
    DisplayText::new(&format!("{} ({})", title.as_str(), bengali_number(seen)))
}

/// Siblings with the same title get a deterministic suffix, " (২)", " (৩)", ..., never merged.
pub(crate) fn disambiguate_titles(nodes: &mut [Node]) {
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for node in nodes.iter_mut() {
        let seen = count.entry(node.title.as_str().to_owned()).or_insert(0);
        *seen += 1;
        node.title = titled(&node.title, *seen);
        disambiguate_titles(&mut node.children);
    }
}
