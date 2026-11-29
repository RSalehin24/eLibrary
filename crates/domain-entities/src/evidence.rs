//! Evidence and confidence on outputs (entities README, section 2: every output item is
//! `{value, evidence, rules, confidence}`). The recognizers are pure and see only text; the
//! caller knows which blocks the text came from and attaches them here.

use domain_document::{BlockId, Confidence, Evidence};

use crate::people::{Credit, Person};

/// The extractor name recorded in evidence.
pub const EXTRACTOR: &str = "domain-entities";

/// The best score a name can reach (token count 2, shape 2, honorific 1).
const BEST_NAME_SCORE: i32 = 5;

/// A recognized value with the reason it was recognized.
#[derive(Debug, Clone, PartialEq)]
pub struct Found<T> {
    pub value: T,
    pub evidence: Evidence,
}

/// `part` out of `whole`, kept between 0 and 1; zero when `whole` is not positive.
#[must_use]
pub fn ratio_confidence(part: i32, whole: i32) -> Confidence {
    if whole <= 0 {
        return Confidence::NONE;
    }
    let ratio = f64::from(part.max(0)) / f64::from(whole);
    Confidence::new(ratio.min(1.0)).unwrap_or(Confidence::NONE)
}

/// How sure a name verdict is: its score over the best possible score. Provisional until the
/// gold baseline.
#[must_use]
pub fn person_confidence(person: &Person) -> Confidence {
    ratio_confidence(person.score, BEST_NAME_SCORE)
}

/// Where a value came from: the blocks and the rule that read them.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub blocks: &'a [BlockId],
    pub rule_id: &'a str,
}

/// Wraps `value` with evidence from `source`.
#[must_use]
pub fn found<T>(value: T, source: Source<'_>, confidence: Confidence) -> Found<T> {
    Found {
        value,
        evidence: Evidence {
            block_ids: source.blocks.to_vec(),
            extractor: EXTRACTOR.to_string(),
            rule_id: source.rule_id.to_string(),
            confidence,
        },
    }
}

/// Every credit with its source; the confidence is the person's.
#[must_use]
pub fn found_credits(credits: Vec<Credit>, source: Source<'_>) -> Vec<Found<Credit>> {
    credits
        .into_iter()
        .map(|credit| {
            let confidence = person_confidence(&credit.person);
            found(credit, source, confidence)
        })
        .collect()
}
