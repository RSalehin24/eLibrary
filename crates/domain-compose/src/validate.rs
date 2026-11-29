//! The checks on a composed book (domain model section 10): each finding is typed, with the
//! review item it asks for. A book is ready only when there is no finding; nothing here fixes or
//! hides anything.

use domain_document::TreeIssue;
use domain_entities::{Role, Verdict};

use crate::{BookFacts, Composed, Issue};

/// The review item kinds a finding can ask for (domain model section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    IncompleteSource,
    LockedSource,
    AmbiguousStructure,
    LowConfidenceEntity,
}

/// What is wrong, as a stable code, with the thing it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub review: ReviewKind,
    /// A source path, a section id or a block id, as text.
    pub subject: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ready,
    NeedsReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    pub status: Status,
    pub findings: Vec<Finding>,
}

fn finding(code: &'static str, review: ReviewKind, subject: &str) -> Finding {
    Finding {
        code,
        review,
        subject: subject.to_owned(),
    }
}

fn of_issue(issue: &Issue) -> Finding {
    match issue {
        Issue::Locked { path } => finding("source.locked", ReviewKind::LockedSource, path),
        Issue::Unreachable { path } => {
            finding("source.unreachable", ReviewKind::IncompleteSource, path)
        }
        Issue::NotFetched { path } => {
            finding("source.not_fetched", ReviewKind::IncompleteSource, path)
        }
        Issue::Unreadable { path, .. } => {
            finding("source.unreadable", ReviewKind::IncompleteSource, path)
        }
        Issue::Tree(tree) => of_tree(tree),
    }
}

fn of_tree(issue: &TreeIssue) -> Finding {
    let code = match issue {
        TreeIssue::TooDeep(_) => "tree.too_deep",
        TreeIssue::TooManyNodes(_) => "tree.too_many_nodes",
        TreeIssue::DuplicateSectionId(_) => "tree.duplicate_section_id",
        TreeIssue::SharedBlock(_) => "tree.shared_block",
        TreeIssue::EmptyLeaf(_) => "tree.empty_leaf",
        TreeIssue::InferredWithoutEvidence(_) => "tree.inferred_without_evidence",
    };
    finding(code, ReviewKind::AmbiguousStructure, &format!("{issue:?}"))
}

fn has_body(composed: &Composed) -> bool {
    composed
        .tree
        .nodes()
        .iter()
        .any(|(_, node)| !node.own_blocks.is_empty())
}

fn people(facts: &BookFacts) -> Vec<Finding> {
    let writers: Vec<_> = facts
        .credits
        .iter()
        .filter(|c| c.value.role == Role::Writer)
        .collect();
    let sure = writers
        .iter()
        .any(|c| c.value.person.verdict == Verdict::Person);
    let missing = (!sure).then(|| finding("entity.no_author", ReviewKind::LowConfidenceEntity, ""));
    let doubtful = facts
        .credits
        .iter()
        .filter(|c| c.value.person.verdict != Verdict::Person)
        .map(|c| {
            finding(
                "entity.doubtful_name",
                ReviewKind::LowConfidenceEntity,
                c.value.person.name.as_str(),
            )
        });
    missing.into_iter().chain(doubtful).collect()
}

/// Checks a composed book and its facts.
#[must_use]
pub fn validate(composed: &Composed, facts: &BookFacts, has_title: bool) -> Validation {
    let mut findings: Vec<Finding> = composed.issues.iter().map(of_issue).collect();
    let nothing = !has_body(composed);
    findings.extend(nothing.then(|| finding("source.no_body", ReviewKind::IncompleteSource, "")));
    findings.extend(
        (!has_title).then(|| finding("book.no_title", ReviewKind::LowConfidenceEntity, "")),
    );
    findings.extend(people(facts));
    let status = if findings.is_empty() {
        Status::Ready
    } else {
        Status::NeedsReview
    };
    Validation { status, findings }
}
