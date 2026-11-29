//! The duplicate decision (domain model section 9, REQ-ING-023, INV-ING-023): from the facts
//! catalog reports about books whose title key equals ours, one of four classes. Pure and
//! total; near matches (a loose key only) are never an input, so they cannot change the class.

/// What the document side knows about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeFacts {
    /// At least one author, and none of them doubtful.
    pub authors_confident: bool,
    pub has_category: bool,
}

/// How the authors of the document and of a catalog book relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorOverlap {
    /// The catalog book has no author on record.
    CandidateHasNone,
    /// Both sides have authors and none is shared.
    Disjoint,
    Shared,
}

/// Whether one aspect (category, edition, translators) is the same on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Same,
    Differs,
}

/// What catalog says about one book with an equal title key (its `evidence`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateFacts {
    pub deleted: bool,
    pub authors: AuthorOverlap,
    /// `Same` when at least one category is shared.
    pub category: Comparison,
    pub edition: Comparison,
    pub translators: Comparison,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    ExactDuplicate,
    NewEdition,
    NewWork,
    NeedsReview,
}

/// Why a decision is `NeedsReview`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    AuthorUncertain,
    CategoryMissing,
    CandidateAuthorMissing,
    CategoryDiffers,
    MatchesDeletedBook,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub outcome: Outcome,
    pub reason: Option<Reason>,
    /// The indexes of the candidates that decided it, ascending; empty when there are none.
    pub decisive: Vec<usize>,
}

fn review(reason: Reason) -> (Outcome, Option<Reason>) {
    (Outcome::NeedsReview, Some(reason))
}

/// The class one candidate alone gives (the table of section 9, row by row).
fn verdict(c: CandidateFacts) -> (Outcome, Option<Reason>) {
    match (c.authors, c.translators) {
        (AuthorOverlap::CandidateHasNone, _) => return review(Reason::CandidateAuthorMissing),
        (AuthorOverlap::Disjoint, _) | (_, Comparison::Differs) => return (Outcome::NewWork, None),
        (AuthorOverlap::Shared, Comparison::Same) => {}
    }
    let base = match (c.edition, c.category) {
        (Comparison::Differs, _) => (Outcome::NewEdition, None),
        (Comparison::Same, Comparison::Same) => (Outcome::ExactDuplicate, None),
        (Comparison::Same, Comparison::Differs) => review(Reason::CategoryDiffers),
    };
    // A soft-deleted book is never resurrected by title (rule 5).
    if c.deleted && matches!(base.0, Outcome::ExactDuplicate | Outcome::NewEdition) {
        return review(Reason::MatchesDeletedBook);
    }
    base
}

/// Which class wins when candidates disagree: an exact duplicate, then a review, then a new
/// edition, then a new work (my choice; the plan says the first decisive step wins).
fn precedence(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::ExactDuplicate => 3,
        Outcome::NeedsReview => 2,
        Outcome::NewEdition => 1,
        Outcome::NewWork => 0,
    }
}

fn without_candidates(probe: ProbeFacts) -> Decision {
    let (outcome, reason) = if probe.has_category {
        (Outcome::NewWork, None)
    } else {
        review(Reason::CategoryMissing)
    };
    Decision {
        outcome,
        reason,
        decisive: Vec::new(),
    }
}

/// Classifies a document against the catalog books with an equal title key.
#[must_use]
pub fn classify_match(probe: ProbeFacts, candidates: &[CandidateFacts]) -> Decision {
    if !probe.authors_confident {
        return Decision {
            outcome: Outcome::NeedsReview,
            reason: Some(Reason::AuthorUncertain),
            decisive: Vec::new(),
        };
    }
    let verdicts: Vec<(Outcome, Option<Reason>)> =
        candidates.iter().copied().map(verdict).collect();
    let Some(best) = verdicts.iter().map(|(o, _)| precedence(*o)).max() else {
        return without_candidates(probe);
    };
    let decisive: Vec<usize> = verdicts
        .iter()
        .enumerate()
        .filter(|(_, (outcome, _))| precedence(*outcome) == best)
        .map(|(index, _)| index)
        .collect();
    let first = decisive.first().and_then(|i| verdicts.get(*i));
    Decision {
        outcome: first.map_or(Outcome::NewWork, |(o, _)| *o),
        reason: first.and_then(|(_, r)| *r),
        decisive,
    }
}
