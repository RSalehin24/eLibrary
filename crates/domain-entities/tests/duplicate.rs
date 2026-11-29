//! The duplicate decision table (domain model section 9): one test per row, and the properties
//! that make it safe (an uncertain author is always a review; the order of candidates does not
//! change the class).

use domain_entities::{
    AuthorOverlap, CandidateFacts, Comparison, Outcome, ProbeFacts, Reason, classify_match,
};
use proptest::prelude::*;

const SURE: ProbeFacts = ProbeFacts {
    authors_confident: true,
    has_category: true,
};

const SAME: CandidateFacts = CandidateFacts {
    deleted: false,
    authors: AuthorOverlap::Shared,
    category: Comparison::Same,
    edition: Comparison::Same,
    translators: Comparison::Same,
};

fn with(change: impl FnOnce(&mut CandidateFacts)) -> CandidateFacts {
    let mut facts = SAME;
    change(&mut facts);
    facts
}

fn outcome(candidates: &[CandidateFacts]) -> Outcome {
    classify_match(SURE, candidates).outcome
}

#[test]
fn the_table_row_by_row() {
    assert_eq!(outcome(&[SAME]), Outcome::ExactDuplicate);
    assert_eq!(
        outcome(&[with(|c| c.edition = Comparison::Differs)]),
        Outcome::NewEdition
    );
    assert_eq!(
        outcome(&[with(|c| c.authors = AuthorOverlap::Disjoint)]),
        Outcome::NewWork
    );
    assert_eq!(
        outcome(&[with(|c| c.translators = Comparison::Differs)]),
        Outcome::NewWork
    );
    assert_eq!(
        outcome(&[with(|c| c.authors = AuthorOverlap::CandidateHasNone)]),
        Outcome::NeedsReview
    );
}

#[test]
fn a_shared_author_and_edition_with_another_category_is_a_review() {
    let decision = classify_match(SURE, &[with(|c| c.category = Comparison::Differs)]);
    assert_eq!(decision.outcome, Outcome::NeedsReview);
    assert_eq!(decision.reason, Some(Reason::CategoryDiffers));
}

#[test]
fn a_deleted_book_is_never_matched_automatically() {
    let decision = classify_match(SURE, &[with(|c| c.deleted = true)]);
    assert_eq!(decision.outcome, Outcome::NeedsReview);
    assert_eq!(decision.reason, Some(Reason::MatchesDeletedBook));
    // A deleted book by someone else is just another work.
    let other = with(|c| {
        c.deleted = true;
        c.authors = AuthorOverlap::Disjoint;
    });
    assert_eq!(outcome(&[other]), Outcome::NewWork);
}

#[test]
fn no_candidate_is_a_new_work_only_with_certain_author_and_category() {
    assert_eq!(outcome(&[]), Outcome::NewWork);
    let no_category = ProbeFacts {
        has_category: false,
        ..SURE
    };
    let decision = classify_match(no_category, &[]);
    assert_eq!(decision.reason, Some(Reason::CategoryMissing));
    let doubtful = ProbeFacts {
        authors_confident: false,
        ..SURE
    };
    let decision = classify_match(doubtful, &[]);
    assert_eq!(decision.outcome, Outcome::NeedsReview);
    assert_eq!(decision.reason, Some(Reason::AuthorUncertain));
}

#[test]
fn several_candidates_resolve_by_precedence_and_name_the_decisive_ones() {
    let candidates = [
        with(|c| c.authors = AuthorOverlap::Disjoint),
        with(|c| c.edition = Comparison::Differs),
        SAME,
        SAME,
    ];
    let decision = classify_match(SURE, &candidates);
    assert_eq!(decision.outcome, Outcome::ExactDuplicate);
    assert_eq!(decision.decisive, [2, 3]);
}

fn comparison(differs: bool) -> Comparison {
    if differs {
        Comparison::Differs
    } else {
        Comparison::Same
    }
}

fn facts() -> impl Strategy<Value = CandidateFacts> {
    (any::<bool>(), 0..3_u8, any::<[bool; 3]>()).prop_map(|(deleted, authors, differs)| {
        let [category, edition, translators] = differs.map(comparison);
        let authors = match authors {
            0 => AuthorOverlap::CandidateHasNone,
            1 => AuthorOverlap::Disjoint,
            _ => AuthorOverlap::Shared,
        };
        CandidateFacts {
            deleted,
            authors,
            category,
            edition,
            translators,
        }
    })
}

proptest! {
    #[test]
    fn an_uncertain_author_is_always_a_review(candidates in proptest::collection::vec(facts(), 0..6)) {
        let doubtful = ProbeFacts { authors_confident: false, ..SURE };
        prop_assert_eq!(classify_match(doubtful, &candidates).outcome, Outcome::NeedsReview);
    }

    #[test]
    fn the_class_does_not_depend_on_the_order(candidates in proptest::collection::vec(facts(), 0..6)) {
        let mut reversed = candidates.clone();
        reversed.reverse();
        prop_assert_eq!(outcome(&candidates), outcome(&reversed));
    }

    #[test]
    fn an_exact_duplicate_is_never_a_deleted_book(candidates in proptest::collection::vec(facts(), 1..6)) {
        let decision = classify_match(SURE, &candidates);
        if decision.outcome == Outcome::ExactDuplicate {
            prop_assert!(decision.decisive.iter().all(|i| candidates.get(*i).is_some_and(|c| !c.deleted)));
        }
    }
}
