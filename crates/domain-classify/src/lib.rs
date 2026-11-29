//! Block classification, pure (planning: classification README): each block receives exactly one
//! label, chosen by dynamic programming over the sequence under a grammar. This crate holds the
//! decoder; the label set, emission rules and grammar are supplied by the caller.

mod back;
mod dispose;
mod labels;
mod place;
mod rules;
mod viterbi;

pub use back::{BackLexicons, classify_back};
pub use dispose::{Context, Disposed, Fate, Params, Section, dispose};
pub use labels::{BackGrammar, FrontGrammar, LABELS, Label};
pub use place::{Placed, place_back, place_front};
pub use rules::{Classified, Decision, Hints, Lexicons, classify_front, is_heading_like};
pub use viterbi::{Decoded, Grammar, decode};
