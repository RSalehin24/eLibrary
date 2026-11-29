//! Block classification, pure (planning: classification README): each block receives exactly one
//! label, chosen by dynamic programming over the sequence under a grammar. This crate holds the
//! decoder; the label set, emission rules and grammar are supplied by the caller.

mod labels;
mod rules;
mod viterbi;

pub use labels::{FrontGrammar, LABELS, Label};
pub use rules::{Classified, Decision, Hints, Lexicons, classify_front};
pub use viterbi::{Decoded, Grammar, decode};
